//! Entity-bound looping sounds (`entityState.loopSound`, `trap_S_AddLoopingSound`).

use std::collections::HashMap;

use bevy::prelude::*;

use super::despawn_sound;
use crate::audio::cache::normalize_sound_path_cow;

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
/// `readySound` / `firingSound` / `missileSound` loops), grouped by entity number so coexisting
/// server and weapon-script loops play concurrently. Paths are stored normalized; steady-state
/// refreshes do not allocate.
#[derive(Resource, Default, Debug)]
pub struct LoopingEntitySounds {
    pub(super) active: HashMap<u16, Vec<ActiveLoopingSound>>,
}

impl LoopingEntitySounds {
    /// Number of currently active looping entity sounds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.active.values().map(Vec::len).sum()
    }

    /// Returns `true` when no entity looping sounds are active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// Returns any tracked looping sound entry for `entity_num`, if active.
    #[must_use]
    pub fn get(&self, entity_num: u16) -> Option<&ActiveLoopingSound> {
        self.active.get(&entity_num)?.first()
    }

    /// Returns the tracked looping sound entry for `(entity_num, path)`, if active.
    #[must_use]
    pub fn get_sound(&self, entity_num: u16, path: &str) -> Option<&ActiveLoopingSound> {
        let normalized = normalize_sound_path_cow(path);
        self.active
            .get(&entity_num)?
            .iter()
            .find(|e| e.path == normalized.as_ref())
    }

    /// Number of active looping sounds attached to `entity_num`.
    #[must_use]
    pub fn entity_count(&self, entity_num: u16) -> usize {
        self.active.get(&entity_num).map_or(0, Vec::len)
    }

    /// Removes the `(entity_num, normalized_path)` entry, returning it.
    pub(super) fn take(&mut self, entity_num: u16, normalized: &str) -> Option<ActiveLoopingSound> {
        let entries = self.active.get_mut(&entity_num)?;
        let idx = entries.iter().position(|e| e.path == normalized)?;
        let entry = entries.swap_remove(idx);
        if entries.is_empty() {
            self.active.remove(&entity_num);
        }
        Some(entry)
    }

    /// Stops and despawns a single `(entity_num, path)` looping sound if present.
    pub fn stop_sound(&mut self, commands: &mut Commands, entity_num: u16, path: &str) -> bool {
        let Some(entry) = self.take(entity_num, &normalize_sound_path_cow(path)) else {
            return false;
        };
        despawn_sound(commands, entry.entity);
        true
    }

    /// Stops and despawns every looping sound attached to `entity_num`.
    pub fn stop_entity(&mut self, commands: &mut Commands, entity_num: u16) -> bool {
        let Some(entries) = self.active.remove(&entity_num) else {
            return false;
        };
        for entry in entries {
            despawn_sound(commands, entry.entity);
        }
        true
    }

    /// Stops and despawns any looping entity sound that was not refreshed on `current_frame`.
    ///
    /// Matches id Tech 3 / W:ET `S_ClearLoopingSounds` / `S_AddLoopingSound` semantics so
    /// entities leaving the snapshot / PVS without an explicit `StopEntity` never leak emitters.
    pub fn prune_stale(&mut self, commands: &mut Commands, current_frame: u64) -> usize {
        let mut pruned = 0;
        self.active.retain(|_, entries| {
            entries.retain(|entry| {
                let stale = entry.last_seen_frame < current_frame;
                if stale {
                    despawn_sound(commands, entry.entity);
                    pruned += 1;
                }
                !stale
            });
            !entries.is_empty()
        });
        pruned
    }

    /// Stops and despawns all tracked looping entity sounds (e.g. on map restart).
    pub fn despawn_all(&mut self, commands: &mut Commands) -> usize {
        let mut count = 0;
        for (_, entries) in self.active.drain() {
            count += entries.len();
            for entry in entries {
                despawn_sound(commands, entry.entity);
            }
        }
        count
    }
}
