//! 3D spatial sound playback events, vsay routing, and looping entity sound lifecycle.

use std::collections::HashMap;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::prelude::*;
use bevy_seedling::prelude::{
    SamplePlayer, SpatialBasicNode, SpatialListener3D, SpatialScale, Volume as SeedlingVolume,
};
use bevy_seedling::sample_effects;

use crate::audio::buses::{
    AudioBus, EffectsBusPool, EffectsSpatialPool, MusicBusPool, UiBusPool, VoiceBusPool,
    VoiceSpatialPool, linear_to_seedling_volume,
};
use crate::audio::cache::{AudioVfs, SoundCache, normalize_sound_path};

/// Default ET world-unit-to-Firewheel spatial scale (`1 / 48.0`, ~1.2m per 48 ET units).
pub const DEFAULT_ET_SPATIAL_SCALE: f32 = 1.0 / 48.0;

/// Firewheel reference attenuation distance where spatial amplitude drops to ~-24 dB (`~80` scaled units).
pub const SPATIAL_REFERENCE_DISTANCE: f32 = 40.0;

/// Default audible range (world units) for proximity non-team vsay voice lines.
pub const DEFAULT_VSAY_MAX_DISTANCE: f32 = 1024.0;

/// Default audible range (world units) for `entityState.loopSound` emitters.
const DEFAULT_LOOPING_MAX_DISTANCE: f32 = 768.0;

/// Buffered Bevy message requesting audio playback through Firewheel (`bevy_seedling`).
#[derive(Message, Debug, Clone)]
pub enum PlaySoundEvent {
    /// 3D positioned sound (`EV_GENERAL_SOUND`, `EV_FIRE_WEAPON`, footsteps, explosions).
    Spatial {
        path: String,
        pos: Vec3,
        volume: f32,
        max_distance: f32,
        bus: AudioBus,
    },
    /// Non-spatial global sound (`EV_GLOBAL_SOUND`, announcer *"Dynamite planted!"*, UI clicks).
    Global {
        path: String,
        volume: f32,
        bus: AudioBus,
    },
    /// Quick-chat / voice radio command (`vsay` / `vsay_team`).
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
}

/// Buffered Bevy message instructing the audio system to stop and despawn all active
/// entity looping sounds (e.g., on map restart, disconnect, or round reset).
#[derive(Message, Debug, Clone, Copy, Default)]
pub struct ClearLoopingSoundsEvent;

/// Active entity-bound looping sound record tracked by [`LoopingEntitySounds`].
#[derive(Debug, Clone)]
pub struct ActiveLoopingSound {
    pub entity: Entity,
    pub path: String,
    pub pos: Vec3,
}

/// Tracks active `entityState.loopSound` sample entities keyed by network `entity_num`
/// so positions update smoothly and handles clean up on entity despawn or map restart.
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
            commands.entity(entry.entity).despawn();
            true
        } else {
            false
        }
    }

    /// Stops and despawns all tracked looping entity sounds (e.g. on map restart).
    pub fn despawn_all(&mut self, commands: &mut Commands) -> usize {
        let count = self.active.len();
        for (_, entry) in self.active.drain() {
            commands.entity(entry.entity).despawn();
        }
        count
    }
}

/// Computes a Firewheel [`SpatialScale`] scalar so that a sound with `max_distance`
/// attenuates smoothly over its requested world-unit radius.
#[inline]
#[must_use]
pub fn compute_spatial_scale(max_distance: f32) -> f32 {
    if !max_distance.is_finite() || max_distance <= 1.0 {
        DEFAULT_ET_SPATIAL_SCALE
    } else {
        (SPATIAL_REFERENCE_DISTANCE / max_distance).clamp(1e-4, 1.0)
    }
}

/// Resolves a W:ET vsay identifier (such as `"Medic"`, `"NeedAmmo"`, `"DynamitePlanted"`,
/// or an explicit VFS path) into a normalized `.wav` VFS path.
#[must_use]
pub fn resolve_vsay_sound_path(voice_id: &str) -> String {
    let trimmed = voice_id.trim();
    if trimmed.contains('/') || trimmed.contains('\\') {
        return normalize_sound_path(trimmed);
    }

    match trimmed.to_ascii_lowercase().as_str() {
        "medic" => "sound/chat/allies/21a.wav".to_owned(),
        "needammo" => "sound/chat/allies/22a.wav".to_owned(),
        "needbackup" => "sound/chat/allies/23a.wav".to_owned(),
        "needengineer" => "sound/chat/allies/24a.wav".to_owned(),
        "fireinthehole" => "sound/chat/allies/34a.wav".to_owned(),
        "dynamiteplanted" => "sound/chat/allies/35a.wav".to_owned(),
        "dynamitedefused" => "sound/chat/allies/36a.wav".to_owned(),
        "affirmative" => "sound/chat/allies/54a.wav".to_owned(),
        "negative" => "sound/chat/allies/55a.wav".to_owned(),
        "thanks" => "sound/chat/allies/56a.wav".to_owned(),
        other => format!("sound/chat/{other}.wav"),
    }
}

/// Ensures the primary [`Camera3d`] carries a [`SpatialListener3D`] component when no
/// listener has been explicitly spawned yet.
pub fn attach_spatial_listener_to_camera(
    mut commands: Commands,
    existing_listeners: Query<Entity, With<SpatialListener3D>>,
    cameras: Query<Entity, (With<Camera3d>, Without<SpatialListener3D>)>,
) {
    if !existing_listeners.is_empty() {
        return;
    }
    if let Some(camera) = cameras.iter().next() {
        commands.entity(camera).insert(SpatialListener3D);
    }
}

/// Handles [`ClearLoopingSoundsEvent`] by despawning every active entity loop sound.
pub fn handle_clear_looping_sounds(
    mut commands: Commands,
    mut events: MessageReader<ClearLoopingSoundsEvent>,
    mut loops: ResMut<LoopingEntitySounds>,
) {
    if !events.is_empty() {
        events.clear();
        let cleared = loops.despawn_all(&mut commands);
        if cleared > 0 {
            tracing::debug!(cleared, "cleared active looping entity sounds");
        }
    }
}

/// Consumes [`PlaySoundEvent`] messages and dispatches spatial, global, vsay, and
/// looping entity audio playback through `bevy_seedling`.
#[allow(clippy::too_many_arguments)]
pub fn handle_play_sound_events(
    mut commands: Commands,
    mut events: MessageReader<PlaySoundEvent>,
    mut cache: ResMut<SoundCache>,
    mut loops: ResMut<LoopingEntitySounds>,
    vfs: Option<Res<AudioVfs>>,
    embedded: Option<Res<EmbeddedAssetRegistry>>,
    asset_server: Option<Res<AssetServer>>,
    mut transforms: Query<&mut Transform>,
) {
    let vfs_ref = vfs.as_deref().map(|v| v.0.as_ref());
    let embedded_ref = embedded.as_deref();
    let server_ref = asset_server.as_deref();

    for event in events.read() {
        match event {
            PlaySoundEvent::Spatial {
                path,
                pos,
                volume,
                max_distance,
                bus,
            } => {
                let Some(handle) = cache.load_or_get(path, vfs_ref, embedded_ref, server_ref)
                else {
                    continue;
                };
                let sample_vol = linear_to_seedling_volume(*volume);
                let scale = SpatialScale(Vec3::splat(compute_spatial_scale(*max_distance)));
                spawn_spatial_player(&mut commands, handle, *pos, sample_vol, scale, *bus, false);
            }
            PlaySoundEvent::Global { path, volume, bus } => {
                let Some(handle) = cache.load_or_get(path, vfs_ref, embedded_ref, server_ref)
                else {
                    continue;
                };
                let sample_vol = linear_to_seedling_volume(*volume);
                spawn_global_player(&mut commands, handle, sample_vol, *bus);
            }
            PlaySoundEvent::Vsay {
                voice_id,
                sender_pos,
                team_only,
            } => {
                let resolved = resolve_vsay_sound_path(voice_id);
                let Some(handle) = cache.load_or_get(&resolved, vfs_ref, embedded_ref, server_ref)
                else {
                    continue;
                };

                // Team radio calls play globally on the Voice bus; proximity non-team calls
                // spatialize at sender_pos when known.
                if *team_only || sender_pos.is_none() {
                    spawn_global_player(
                        &mut commands,
                        handle,
                        SeedlingVolume::UNITY_GAIN,
                        AudioBus::Voice,
                    );
                } else if let Some(pos) = *sender_pos {
                    let scale = SpatialScale(Vec3::splat(compute_spatial_scale(
                        DEFAULT_VSAY_MAX_DISTANCE,
                    )));
                    spawn_spatial_player(
                        &mut commands,
                        handle,
                        pos,
                        SeedlingVolume::UNITY_GAIN,
                        scale,
                        AudioBus::Voice,
                        false,
                    );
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
                        if let Ok(mut tf) = transforms.get_mut(existing.entity) {
                            tf.translation = *pos;
                        }
                        continue;
                    }
                    let old_entity = existing.entity;
                    loops.active.remove(entity_num);
                    commands.entity(old_entity).despawn();
                }

                let Some(handle) =
                    cache.load_or_get(&normalized, vfs_ref, embedded_ref, server_ref)
                else {
                    continue;
                };
                let scale = SpatialScale(Vec3::splat(compute_spatial_scale(
                    DEFAULT_LOOPING_MAX_DISTANCE,
                )));
                let entity = spawn_spatial_player(
                    &mut commands,
                    handle,
                    *pos,
                    SeedlingVolume::UNITY_GAIN,
                    scale,
                    AudioBus::Effects,
                    true,
                );
                loops.active.insert(
                    *entity_num,
                    ActiveLoopingSound {
                        entity,
                        path: normalized,
                        pos: *pos,
                    },
                );
            }
        }
    }
}

fn spawn_global_player(
    commands: &mut Commands,
    handle: Handle<bevy_seedling::prelude::AudioSample>,
    volume: SeedlingVolume,
    bus: AudioBus,
) -> Entity {
    let player = SamplePlayer::new(handle).with_volume(volume);
    match bus {
        AudioBus::Master | AudioBus::Effects => commands.spawn((EffectsBusPool, player)).id(),
        AudioBus::Music => commands.spawn((MusicBusPool, player)).id(),
        AudioBus::Voice => commands.spawn((VoiceBusPool, player)).id(),
        AudioBus::Ui => commands.spawn((UiBusPool, player)).id(),
    }
}

fn spawn_spatial_player(
    commands: &mut Commands,
    handle: Handle<bevy_seedling::prelude::AudioSample>,
    pos: Vec3,
    volume: SeedlingVolume,
    scale: SpatialScale,
    bus: AudioBus,
    looping: bool,
) -> Entity {
    let mut player = SamplePlayer::new(handle).with_volume(volume);
    if looping {
        player = player.looping();
    }
    let transform = Transform::from_translation(pos);
    let effects = sample_effects![(SpatialBasicNode::default(), scale)];

    match bus {
        AudioBus::Voice => commands
            .spawn((VoiceSpatialPool, transform, player, effects))
            .id(),
        AudioBus::Master | AudioBus::Effects | AudioBus::Music | AudioBus::Ui => commands
            .spawn((EffectsSpatialPool, transform, player, effects))
            .id(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vsay_resolution_and_spatial_scale_math() {
        assert_eq!(
            resolve_vsay_sound_path("Medic"),
            "sound/chat/allies/21a.wav"
        );
        assert_eq!(
            resolve_vsay_sound_path("DynamitePlanted"),
            "sound/chat/allies/35a.wav"
        );
        assert_eq!(
            resolve_vsay_sound_path("Sound\\Chat\\Custom.OGG"),
            "sound/chat/custom.ogg"
        );

        let near_scale = compute_spatial_scale(300.0);
        let far_scale = compute_spatial_scale(1200.0);
        assert!(near_scale > far_scale);
        assert_eq!(compute_spatial_scale(0.0), DEFAULT_ET_SPATIAL_SCALE);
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
            },
        );
        loops.active.insert(
            12,
            ActiveLoopingSound {
                entity: e2,
                path: "sound/vehicles/tank/idle.wav".to_owned(),
                pos: Vec3::new(10.0, 0.0, 0.0),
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
}
