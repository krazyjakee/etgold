//! ECS resources and per-vehicle state tracking for active vehicle engines and classic feeds.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;

use super::model::{
    EngineAudioModel, EngineMixOutput, EngineTuning, SuspensionThumpModel, TurretAudioModel,
    VehicleLoopSpec, VehicleRevCue,
};
use crate::audio::channels::effective_range;
use crate::audio::playback::despawn_sound;

/// Unique key distinguishing Native `ET_VEHICLE` instances from classic W:ET `ET_MOVER` vehicles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VehicleAudioKey {
    /// ETGold Native drivable vehicle (`ET_VEHICLE`).
    Native(i32),
    /// Original W:ET scripted vehicle (`ET_MOVER` playing a `sound/vehicles/` engine loop).
    Classic(i32),
}

impl VehicleAudioKey {
    #[must_use]
    pub const fn entity_num(self) -> i32 {
        match self {
            Self::Native(n) | Self::Classic(n) => n,
        }
    }
}

/// One classic W:ET vehicle engine loop observation routed from `route_cgame_output_system`.
#[derive(Debug, Clone)]
pub struct ClassicEngineObservation {
    pub entity_num: i32,
    pub spec: VehicleLoopSpec,
    /// Source world position in ET Z-up Quake units.
    pub origin_et: glam::Vec3,
    pub volume: f32,
    pub range: f32,
}

/// Per-frame staging buffer connecting `route_cgame_output_system` (classic W:ET `ET_MOVER`
/// audio events) to [`super::update_vehicle_engine_audio`].
#[derive(Resource, Default, Debug)]
pub struct VehicleEngineFeed {
    pub(super) classic_loops: Vec<ClassicEngineObservation>,
    pub(super) classic_stops: Vec<i32>,
    pub(super) classic_rev_cues: Vec<(i32, VehicleRevCue)>,
}

impl VehicleEngineFeed {
    /// Queues a classic W:ET vehicle engine loop observation for this frame.
    pub fn push_loop(&mut self, obs: ClassicEngineObservation) {
        self.classic_loops.push(obs);
    }

    /// Marks `entity_num` as having received `StopEntity` this frame.
    pub fn push_stop(&mut self, entity_num: i32) {
        self.classic_stops.push(entity_num);
    }

    /// Records a classic map script `revup` / `revdown` one-shot on `entity_num`.
    pub fn push_rev_cue(&mut self, entity_num: i32, cue: VehicleRevCue) {
        self.classic_rev_cues.push((entity_num, cue));
    }

    /// Clears all staged events (map restart / disconnect).
    pub fn clear(&mut self) {
        self.classic_loops.clear();
        self.classic_stops.clear();
        self.classic_rev_cues.clear();
    }
}

/// Live ECS sample-player handles owned by one active vehicle.
#[derive(Debug, Default)]
pub(super) struct VehicleEmitterHandles {
    pub(super) idle: Option<Entity>,
    /// `true` once `idle_path` failed to load from VFS, avoiding per-frame cache retries.
    pub(super) idle_missing: bool,
    pub(super) move_layer: Option<Entity>,
    /// `true` once we tried loading `move_path` and confirmed it is missing in the VFS, so we
    /// operate cleanly in single-layer mode without retrying every frame.
    pub(super) move_missing: bool,
    /// Optional continuous track clatter or tyre roll loop emitter (`[audio] track_or_tyre_loop`).
    pub(super) track_or_tyre: Option<Entity>,
    pub(super) track_or_tyre_missing: bool,
    pub(super) turret_spin: Option<Entity>,
    pub(super) turret_missing: bool,
    /// Engine loop emitters spawned over this vehicle's lifetime (debug diagnostics).
    pub(super) loop_spawns: u32,
    /// Engine loop emitters that disappeared under us (despawned by the pool) and had to be
    /// respawned (debug diagnostics).
    pub(super) loop_vanished: u32,
}

impl VehicleEmitterHandles {
    pub(super) fn has_engine_emitters(&self) -> bool {
        self.idle.is_some() || self.move_layer.is_some() || self.track_or_tyre.is_some()
    }

    pub(super) fn despawn_engine(&mut self, commands: &mut Commands) {
        if let Some(e) = self.idle.take() {
            despawn_sound(commands, e);
        }
        if let Some(e) = self.move_layer.take() {
            despawn_sound(commands, e);
        }
        if let Some(e) = self.track_or_tyre.take() {
            despawn_sound(commands, e);
        }
    }

    pub(super) fn despawn_turret(&mut self, commands: &mut Commands) {
        if let Some(e) = self.turret_spin.take() {
            despawn_sound(commands, e);
        }
    }

    pub(super) fn despawn_all(&mut self, commands: &mut Commands) {
        self.despawn_engine(commands);
        self.despawn_turret(commands);
    }
}

/// Tracked audio state for one active vehicle (Native or classic).
#[derive(Debug)]
pub struct ActiveVehicleEngine {
    pub spec: VehicleLoopSpec,
    pub model: EngineAudioModel,
    pub turret: TurretAudioModel,
    pub thump: SuspensionThumpModel,
    pub(super) handles: VehicleEmitterHandles,
    pub(super) last_origin_et: glam::Vec3,
    pub(super) last_hull_yaw: Option<f32>,
    pub(super) last_turret_yaw: Option<f32>,
    pub(super) last_range: f32,
    pub(super) last_volume_scale: f32,
    pub(super) last_mix: Option<EngineMixOutput>,
    /// Last frame's local-seat / occupancy / speed inputs (debug diagnostics).
    pub(super) diag_local: bool,
    pub(super) diag_occupied: usize,
    pub(super) diag_speed: f32,
}

impl ActiveVehicleEngine {
    pub(super) fn new(
        spec: VehicleLoopSpec,
        tuning: EngineTuning,
        is_classic: bool,
        entity_num: i32,
        origin_et: glam::Vec3,
        range: f32,
        volume_scale: f32,
    ) -> Self {
        let model = EngineAudioModel::with_tuning(spec.archetype, tuning, is_classic, entity_num);
        Self {
            spec,
            model,
            turret: TurretAudioModel::default(),
            thump: SuspensionThumpModel::default(),
            handles: VehicleEmitterHandles::default(),
            last_origin_et: origin_et,
            last_hull_yaw: None,
            last_turret_yaw: None,
            last_range: effective_range(range),
            last_volume_scale: volume_scale,
            last_mix: None,
            diag_local: false,
            diag_occupied: 0,
            diag_speed: 0.0,
        }
    }

    /// Active idle loop ECS entity, if spawned.
    #[must_use]
    pub const fn idle_entity(&self) -> Option<Entity> {
        self.handles.idle
    }

    /// Active move loop ECS entity, if spawned.
    #[must_use]
    pub const fn move_entity(&self) -> Option<Entity> {
        self.handles.move_layer
    }

    /// Active track/tyre roll loop ECS entity, if spawned.
    #[must_use]
    pub const fn track_or_tyre_entity(&self) -> Option<Entity> {
        self.handles.track_or_tyre
    }

    /// Last evaluated mix output, if ticked at least once.
    #[must_use]
    pub const fn last_mix(&self) -> Option<EngineMixOutput> {
        self.last_mix
    }
}

/// Manages all live continuous vehicle engine, turret, and suspension emitters.
#[derive(Resource, Default, Debug)]
pub struct VehicleEngineAudio {
    pub(super) vehicles: HashMap<VehicleAudioKey, ActiveVehicleEngine>,
    pub(super) last_listener_pos: Option<Vec3>,
    pub(super) seen_scratch: HashSet<VehicleAudioKey>,
    pub(super) remove_scratch: Vec<VehicleAudioKey>,
}

impl VehicleEngineAudio {
    /// Number of tracked active or fading vehicle engines.
    #[must_use]
    pub fn len(&self) -> usize {
        self.vehicles.len()
    }

    /// Returns `true` when no vehicles are tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.vehicles.is_empty()
    }

    /// Inspects a tracked vehicle engine entry.
    #[must_use]
    pub fn get(&self, key: VehicleAudioKey) -> Option<&ActiveVehicleEngine> {
        self.vehicles.get(&key)
    }

    /// Immediately stops and despawns all tracked vehicle engine and turret emitters (e.g. on
    /// map restart, disconnect, or round reset).
    pub fn despawn_all(&mut self, commands: &mut Commands) -> usize {
        let count = self.vehicles.len();
        for (_, mut entry) in self.vehicles.drain() {
            entry.handles.despawn_all(commands);
        }
        self.last_listener_pos = None;
        count
    }
}
