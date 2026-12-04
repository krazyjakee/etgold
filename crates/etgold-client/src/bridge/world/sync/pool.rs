//! PVS-grace hidden character rigs and the bounded per-`.char` rig reuse pool.

use std::collections::HashMap;

use bevy::prelude::*;

use super::super::LiveEntity;
use super::super::assets::LiveVisual;
use super::queries::LiveCharacterRigQueries;
use crate::render::CharacterAnimState;
use crate::render::bsp_loader::{PvsCluster, PvsCullByLayers};
use crate::render::model_fade::ModelFade;
use crate::render::presets::VisualPreset;

/// Grace window (seconds) a character rig stays hidden in place after leaving the snapshot so
/// PVS/snapshot flicker re-shows the existing rig in O(1) without despawning or respawning.
pub(super) const PVS_DESPAWN_GRACE_SECS: f64 = 1.0;

/// Maximum number of hidden pooled character rigs retained per `(char_path, rank, undressed)` key
/// once their PVS grace period expires.
pub(super) const MAX_POOLED_RIGS_PER_KEY: usize = 6;

/// Sentinel client / entity number written onto parked pooled rigs so gib/hat/weapon queries
/// never match an inactive pooled rig.
const POOLED_CLIENT_NUM: i32 = i32::MIN;

/// Pool key for reusable character rigs: every baked child attachment (`body` / `undressed`,
/// `head`, `md3_*` accessories, `rank` badge) is uniquely determined by these three fields.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RigPoolKey {
    path: String,
    rank: u8,
    undressed: bool,
}

/// A character rig temporarily hidden after leaving the snapshot, awaiting either PVS re-entry
/// (re-shown in O(1)) or expiry into the bounded rig pool.
pub(super) struct GraceHiddenRig {
    pub(super) entity: Entity,
    pub(super) visual: LiveVisual,
    hidden_since_secs: f64,
}

/// Map / VFS / render-preset context under which pooled and grace-hidden rigs remain valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PoolContext {
    pub(super) map_ptr: usize,
    pub(super) vfs_id: usize,
    pub(super) texture_epoch: u64,
    pub(super) preset: VisualPreset,
}

/// Manages PVS-grace hidden character rigs and the bounded per-`.char` rig reuse pool.
#[derive(Default)]
pub(super) struct CharacterRigPool {
    /// Entities recently absent from the snapshot, keyed by server entity number.
    grace_hidden: HashMap<i32, GraceHiddenRig>,
    /// Rigs retired by a visual mismatch mid-frame, parked at end of frame so held-weapon
    /// cleanup runs before the rig can be popped for another entity.
    pending_pool: Vec<(Entity, LiveVisual)>,
    /// Bounded pool of hidden, disarmed character rigs ready to re-arm in O(1).
    pooled: HashMap<RigPoolKey, Vec<Entity>>,
    /// Map/VFS/material context that owns the currently retained rigs.
    context: Option<PoolContext>,
}

impl CharacterRigPool {
    /// Clears and returns all retained rigs if the map, VFS, texture epoch, or visual preset
    /// changed so stale rigs never leak across maps or material reloads.
    pub(super) fn sync_context(&mut self, ctx: PoolContext) -> Vec<Entity> {
        let stale = if self.context.is_some_and(|prev| prev != ctx) {
            self.drain_all()
        } else {
            Vec::new()
        };
        self.context = Some(ctx);
        stale
    }

    /// Moves a character rig into the PVS grace map; returns any displaced entity for despawn.
    pub(super) fn hide_for_grace(
        &mut self,
        entity_num: i32,
        entity: Entity,
        visual: LiveVisual,
        now_secs: f64,
    ) -> Option<Entity> {
        self.grace_hidden
            .insert(
                entity_num,
                GraceHiddenRig {
                    entity,
                    visual,
                    hidden_since_secs: now_secs,
                },
            )
            .map(|old| old.entity)
    }

    /// Takes a grace-hidden character rig back when `entity_num` re-enters the snapshot.
    pub(super) fn take_grace(&mut self, entity_num: i32) -> Option<GraceHiddenRig> {
        self.grace_hidden.remove(&entity_num)
    }

    /// Queues a mismatched character rig to be parked in the pool at the end of the frame.
    pub(super) fn push_pending_pool(&mut self, entity: Entity, visual: LiveVisual) {
        self.pending_pool.push((entity, visual));
    }

    /// Drains any pending mid-frame retired rigs into `out`.
    pub(super) fn drain_pending_into(&mut self, out: &mut Vec<(Entity, LiveVisual)>) {
        out.append(&mut self.pending_pool);
    }

    /// Extracts all grace-hidden rigs whose [`PVS_DESPAWN_GRACE_SECS`] window has elapsed.
    pub(super) fn collect_expired_grace(
        &mut self,
        now_secs: f64,
        out: &mut Vec<(Entity, LiveVisual)>,
    ) {
        if self.grace_hidden.is_empty() {
            return;
        }
        let expired_nums: Vec<i32> = self
            .grace_hidden
            .iter()
            .filter_map(|(&num, entry)| {
                let expired = !now_secs.is_finite()
                    || !entry.hidden_since_secs.is_finite()
                    || now_secs < entry.hidden_since_secs
                    || now_secs - entry.hidden_since_secs >= PVS_DESPAWN_GRACE_SECS;
                expired.then_some(num)
            })
            .collect();
        for num in expired_nums {
            if let Some(entry) = self.grace_hidden.remove(&num) {
                out.push((entry.entity, entry.visual));
            }
        }
    }

    /// Parks `entity` in the bounded pool for `key`; returns `false` when the bucket is full.
    fn try_park_in_pool(&mut self, entity: Entity, key: RigPoolKey) -> bool {
        let bucket = self.pooled.entry(key).or_default();
        if bucket.len() >= MAX_POOLED_RIGS_PER_KEY {
            return false;
        }
        bucket.push(entity);
        true
    }

    /// Pops a hidden pooled rig matching `(path, rank, undressed)` for O(1) re-arming.
    fn pop_pooled(&mut self, path: &str, rank: u8, undressed: bool) -> Option<Entity> {
        if self.pooled.is_empty() {
            return None;
        }
        let key = RigPoolKey {
            path: path.to_owned(),
            rank,
            undressed,
        };
        let bucket = self.pooled.get_mut(&key)?;
        let entity = bucket.pop();
        if bucket.is_empty() {
            self.pooled.remove(&key);
        }
        entity
    }

    /// Drains every grace-hidden, pending, and pooled rig entity (used on disconnect / map
    /// unload so no character rigs leak across maps).
    pub(super) fn drain_all(&mut self) -> Vec<Entity> {
        let mut entities = Vec::with_capacity(
            self.grace_hidden.len() + self.pending_pool.len() + self.pooled.len(),
        );
        for (_, entry) in self.grace_hidden.drain() {
            entities.push(entry.entity);
        }
        for (entity, _) in self.pending_pool.drain(..) {
            entities.push(entity);
        }
        for (_, mut bucket) in self.pooled.drain() {
            entities.append(&mut bucket);
        }
        self.context = None;
        entities
    }
}

/// Hides a character root while in PVS grace or the rig pool and inserts [`PvsCullByLayers`] so
/// `pvs_visibility_system` cannot unhide it on cluster transitions.
pub(super) fn hide_live_character_entity(
    commands: &mut Commands,
    visibilities: &mut Query<&mut Visibility, With<LiveEntity>>,
    entity: Entity,
) {
    if let Ok(mut vis) = visibilities.get_mut(entity) {
        vis.set_if_neq(Visibility::Hidden);
    } else {
        commands.entity(entity).insert(Visibility::Hidden);
    }
    commands.entity(entity).insert(PvsCullByLayers);
}

/// Restores a character root's visibility when re-entering from PVS grace or the rig pool.
pub(super) fn show_live_character_entity(
    commands: &mut Commands,
    visibilities: &mut Query<&mut Visibility, With<LiveEntity>>,
    entity: Entity,
) {
    if let Ok(mut vis) = visibilities.get_mut(entity) {
        vis.set_if_neq(Visibility::Inherited);
    } else {
        commands.entity(entity).insert(Visibility::Inherited);
    }
    commands.entity(entity).remove::<PvsCullByLayers>();
}

/// Re-arms a hidden pooled character rig matching `(path, rank, undressed)` in O(1), resetting
/// its animation state, rig cadence/pose keys, transform, PVS cluster, and entity number.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_rearm_pooled_character(
    commands: &mut Commands,
    rig_pool: &mut CharacterRigPool,
    char_rigs: &mut LiveCharacterRigQueries<'_, '_>,
    transforms: &mut Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    path: &str,
    rank: u8,
    undressed: bool,
    entity_num: i32,
    transform: Transform,
    pvs: PvsCluster,
) -> Option<Entity> {
    while let Some(pooled) = rig_pool.pop_pooled(path, rank, undressed) {
        let Ok(mut anim) = char_rigs.anim_states.get_mut(pooled) else {
            commands.entity(pooled).try_despawn();
            continue;
        };
        *anim = CharacterAnimState::new(path, entity_num);
        if let Ok(mut rig) = char_rigs.rigs.get_mut(pooled) {
            rig.reset_for_rearm();
        }
        show_live_character_entity(commands, &mut char_rigs.visibilities, pooled);
        if let Ok((mut t, mut pvs_c)) = transforms.get_mut(pooled) {
            *t = transform;
            *pvs_c = pvs;
        } else {
            commands.entity(pooled).insert((transform, pvs));
        }
        commands
            .entity(pooled)
            .insert(LiveEntity { entity_num })
            .remove::<ModelFade>();
        return Some(pooled);
    }
    None
}

/// Parks an expired or mismatched skeletal character rig into the bounded per-`.char` pool (or
/// despawns it when the bucket is full or the entity was a non-skeletal fallback capsule).
pub(super) fn park_or_despawn_character_rig(
    commands: &mut Commands,
    rig_pool: &mut CharacterRigPool,
    char_rigs: &mut LiveCharacterRigQueries<'_, '_>,
    transforms: &mut Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    entity: Entity,
    visual: LiveVisual,
) {
    let LiveVisual::Character {
        path,
        rank,
        undressed,
    } = visual
    else {
        commands.entity(entity).try_despawn();
        return;
    };
    let Ok(mut anim) = char_rigs.anim_states.get_mut(entity) else {
        commands.entity(entity).try_despawn();
        return;
    };
    let Ok(mut rig) = char_rigs.rigs.get_mut(entity) else {
        commands.entity(entity).try_despawn();
        return;
    };
    let key = RigPoolKey {
        path: path.clone(),
        rank,
        undressed,
    };
    if !rig_pool.try_park_in_pool(entity, key) {
        commands.entity(entity).try_despawn();
        return;
    }
    // Disarm the pooled rig so held-weapon cleanup despawns old holders (`weapon = 0`),
    // gib/hat queries ignore it (`client_num = POOLED_CLIENT_NUM`, parked far off-map),
    // and PVS cannot unhide it (`Visibility::Hidden` + `PvsCullByLayers`).
    *anim = CharacterAnimState::new(&path, POOLED_CLIENT_NUM);
    rig.reset_for_rearm();
    hide_live_character_entity(commands, &mut char_rigs.visibilities, entity);
    let parked_tf = Transform::from_translation(Vec3::new(0.0, -100_000.0, 0.0));
    if let Ok((mut t, mut pvs)) = transforms.get_mut(entity) {
        *t = parked_tf;
        *pvs = PvsCluster::from_clusters(Vec::new());
    }
    commands
        .entity(entity)
        .insert(LiveEntity {
            entity_num: POOLED_CLIENT_NUM,
        })
        .remove::<ModelFade>();
}

#[cfg(test)]
mod pvs_pool_tests {
    use bevy::ecs::system::SystemState;

    use super::super::super::{EntityIndexMap, EntitySeenSet};
    use super::*;

    fn char_visual(path: &str, rank: u8, undressed: bool) -> LiveVisual {
        LiveVisual::Character {
            path: path.to_owned(),
            rank,
            undressed,
        }
    }

    #[test]
    fn pvs_grace_hides_and_reuses_rig_within_window_then_expires_to_bounded_pool() {
        let mut world = World::new();
        let e1 = world
            .spawn((
                LiveEntity { entity_num: 3 },
                Visibility::Inherited,
                PvsCluster::from_clusters(Vec::new()),
            ))
            .id();

        let mut pool = CharacterRigPool::default();
        let path = "characters/temperate/axis/soldier.char";
        let vis = char_visual(path, 2, false);

        // Hiding for PVS grace immediately hides visibility and guards against PVS un-hiding.
        {
            let mut state: SystemState<(Commands, Query<&mut Visibility, With<LiveEntity>>)> =
                SystemState::new(&mut world);
            let (mut commands, mut visibilities) = state.get_mut(&mut world).unwrap();
            hide_live_character_entity(&mut commands, &mut visibilities, e1);
            state.apply(&mut world);
        }
        assert_eq!(world.get::<Visibility>(e1), Some(&Visibility::Hidden));
        assert!(world.get::<PvsCullByLayers>(e1).is_some());

        assert!(pool.hide_for_grace(3, e1, vis.clone(), 10.0).is_none());

        // Within the 1.0 s grace window, the rig does not expire and PVS re-entry reclaims it.
        let mut expired = Vec::new();
        pool.collect_expired_grace(10.0 + PVS_DESPAWN_GRACE_SECS * 0.5, &mut expired);
        assert!(expired.is_empty());

        let reclaimed = pool
            .take_grace(3)
            .expect("re-entering within grace window must reclaim existing rig");
        assert_eq!(reclaimed.entity, e1);
        assert_eq!(reclaimed.visual, vis);

        {
            let mut state: SystemState<(Commands, Query<&mut Visibility, With<LiveEntity>>)> =
                SystemState::new(&mut world);
            let (mut commands, mut visibilities) = state.get_mut(&mut world).unwrap();
            show_live_character_entity(&mut commands, &mut visibilities, e1);
            state.apply(&mut world);
        }
        assert_eq!(world.get::<Visibility>(e1), Some(&Visibility::Inherited));
        assert!(world.get::<PvsCullByLayers>(e1).is_none());

        // Leaving again and exceeding PVS_DESPAWN_GRACE_SECS expires the rig into the bounded pool.
        assert!(pool.hide_for_grace(3, e1, vis, 12.0).is_none());
        pool.collect_expired_grace(12.0 + PVS_DESPAWN_GRACE_SECS, &mut expired);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, e1);

        let key = RigPoolKey {
            path: path.to_owned(),
            rank: 2,
            undressed: false,
        };
        assert!(pool.try_park_in_pool(e1, key.clone()));
        // Mismatched rank / undressed must not pop this rig.
        assert_eq!(pool.pop_pooled(path, 0, false), None);
        assert_eq!(pool.pop_pooled(path, 2, true), None);
        // Exact key pops the pooled rig in O(1).
        assert_eq!(pool.pop_pooled(path, 2, false), Some(e1));
        assert_eq!(pool.pop_pooled(path, 2, false), None);

        // Pool stays strictly bounded at MAX_POOLED_RIGS_PER_KEY per key.
        for _ in 0..MAX_POOLED_RIGS_PER_KEY {
            let e = world.spawn_empty().id();
            assert!(pool.try_park_in_pool(e, key.clone()));
        }
        let overflow = world.spawn_empty().id();
        assert!(!pool.try_park_in_pool(overflow, key));
    }

    #[test]
    fn rig_pool_drains_cleanly_on_map_reset_and_context_change() {
        let mut world = World::new();
        let e_grace = world.spawn_empty().id();
        let e_pending = world.spawn_empty().id();
        let e_pooled = world.spawn_empty().id();

        let path = "characters/temperate/allied/medic.char";
        let ctx_map_a = PoolContext {
            map_ptr: 0x1000,
            vfs_id: 0x2000,
            texture_epoch: 1,
            preset: VisualPreset::EtGold,
        };
        let ctx_map_b = PoolContext {
            map_ptr: 0x3000,
            ..ctx_map_a
        };

        let mut pool = CharacterRigPool::default();
        assert!(pool.sync_context(ctx_map_a).is_empty());
        pool.hide_for_grace(1, e_grace, char_visual(path, 0, false), 5.0);
        pool.push_pending_pool(e_pending, char_visual(path, 0, false));
        let pool_key = RigPoolKey {
            path: path.to_owned(),
            rank: 0,
            undressed: false,
        };
        assert!(pool.try_park_in_pool(e_pooled, pool_key));

        // Unchanged map/VFS/preset retains all rigs.
        assert!(pool.sync_context(ctx_map_a).is_empty());

        // Map change drains every grace-hidden, pending, and pooled rig so nothing leaks.
        let drained = pool.sync_context(ctx_map_b);
        assert_eq!(drained.len(), 3);
        assert!(drained.contains(&e_grace));
        assert!(drained.contains(&e_pending));
        assert!(drained.contains(&e_pooled));
        assert!(pool.take_grace(1).is_none());
        assert_eq!(pool.pop_pooled(path, 0, false), None);

        // Disconnect (`drain_all`) also clears everything cleanly.
        let e_after = world.spawn_empty().id();
        pool.hide_for_grace(4, e_after, char_visual(path, 1, true), 9.0);
        assert_eq!(pool.drain_all(), vec![e_after]);
        assert!(pool.drain_all().is_empty());
    }

    #[test]
    fn dense_entity_slot_tables_handle_native_range_overflow_and_generation_wrap() {
        let mut map = EntityIndexMap::default();
        let mut seen = EntitySeenSet::default();

        // Native 0..8192 entity numbers and out-of-range fallback numbers both round-trip.
        let cases = [(0, 10), (63, 20), (8191, 40), (-1, 50), (9000, 60)];
        for &(num, idx) in &cases {
            map.insert(num, idx);
            seen.insert(num);
        }
        for &(num, idx) in &cases {
            assert_eq!(map.get(num), Some(idx));
            assert!(map.contains_key(&num));
            assert!(seen.contains(num));
        }
        assert_eq!(map.get(500), None);
        assert!(!seen.contains(500));

        // O(1) generation clear invalidates all previous entries without re-allocating.
        map.clear();
        seen.clear();
        for &(num, _) in &cases {
            assert_eq!(map.get(num), None);
            assert!(!seen.contains(num));
        }

        // Generation wraparound (`u32::MAX` -> `0` -> `1`) zeroes dense stamps cleanly.
        map.insert(42, 7);
        seen.insert(42);
        map.generation = u32::MAX;
        seen.generation = u32::MAX;
        map.clear();
        seen.clear();
        assert_eq!(map.generation, 1);
        assert_eq!(seen.generation, 1);
        assert_eq!(map.get(42), None);
        assert!(!seen.contains(42));
        map.insert(42, 9);
        seen.insert(42);
        assert_eq!(map.get(42), Some(9));
        assert!(seen.contains(42));
    }
}
