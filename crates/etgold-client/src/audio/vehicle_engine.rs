//! Unified continuous vehicle engine and mechanical audio system for both original W:ET
//! scripted vehicles (`ET_MOVER` tanks, trucks, tugs, custom vehicles) and ETGold Native
//! drivable vehicles (`ET_VEHICLE`).
//!
//! Replaces single-file binary idle/move swaps with:
//! - Dual-layer equal-power idle <-> move crossfading (gracefully degrading to single-layer when a
//!   custom map only provides one loop WAV)
//! - Smooth fade-in/out envelopes and idle-down grace periods (never hard-despawning active audio)
//! - Continuous per-frame virtual RPM, throttle/acceleration load, tank neutral-steer pivot load,
//!   4-speed simulated truck gearbox, subtle organic idle lope, random start phase, and clamped
//!   Doppler shift via live `PlaybackSettings::speed`
//! - Dynamic load-driven lowpass tone filtering, enclosed 1P cabin perspective warmth/narrowing,
//!   and mild distance air-absorption via `SpatialBasicNode` + [`EmitterMuffleCutoff`]
//! - Native transition one-shots (`revup`/`revdown`), tank turret hydraulic traverse audio, and
//!   suspension landing thumps.

pub mod model;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use bevy_seedling::firewheel::nodes::sampler::PlayFrom;
use bevy_seedling::prelude::{
    AudioSample, EffectsQuery, PlaybackSettings, SampleEffects, SamplePlayer, SamplePriority,
    SpatialBasicNode, SpatialListener3D, SpatialScale, Volume as SeedlingVolume,
};
use bevy_seedling::sample_effects;
use etgold_cgame::{CGameModule, decode_vehicle_def_id};
use etgold_net::{ET_VEHICLE, VehicleNetState};
use etgold_physics::shortest_deg_delta;

pub use model::{
    EngineAudioModel, EngineMixOutput, EngineTickInput, EngineTuning, NATIVE_VEHICLE_ENGINE_RANGE,
    SOUND_TANK_IDLE, SOUND_TANK_MOVE, SOUND_TANK_REVDOWN, SOUND_TANK_REVUP, SOUND_TANK_TURRET_SPIN,
    SOUND_TANK_TURRET_START, SOUND_TANK_TURRET_STOP, SOUND_TRUCK_IDLE, SOUND_TRUCK_MOVE,
    SOUND_TRUCK_REVDOWN, SOUND_TRUCK_REVUP, SOUND_VEHICLE_SUSPENSION_THUMP, SUSPENSION_THUMP_RANGE,
    SuspensionThumpModel, TURRET_AUDIO_RANGE, TurretAudioModel, TurretAudioOutput,
    VehicleAudioArchetype, VehicleLoopSpec, VehicleRevCue, classify_vehicle_engine_loop,
    classify_vehicle_rev_cue, doppler_pitch_factor, is_vehicle_engine_loop_path,
};

use crate::audio::buses::{EffectsSpatialPool, linear_to_seedling_volume, spatial_sample_priority};
use crate::audio::channels::{
    NO_MUFFLE_CUTOFF_HZ, audible_cutoff_distance, effective_range,
    et_local_vehicle_distance_attenuation, et_vehicle_distance_attenuation,
    et_vehicle_spatial_node,
};
use crate::audio::playback::{EmitterMuffleCutoff, SoundLoader, despawn_sound};
use crate::audio::scripts::AudioRng;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;

/// Hysteresis multiplier on active vehicle emitters to prevent rapid cull/respawn flicker at the
/// audible range boundary (matches `audio/playback.rs` and `audio/speakers.rs`).
const VEHICLE_STOP_HYSTERESIS: f32 = 1.12;
/// Displacement (Quake units in a single frame) above which a mover is treated as teleported
/// rather than smoothly moving.
const TELEPORT_DIST_SQ: f32 = 160.0 * 160.0;
/// Gain floor below which a spatial emitter's volume is updated only when it crosses silence.
const GAIN_UPDATE_EPS: f32 = 1e-3;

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
/// audio events) to [`update_vehicle_engine_audio`].
#[derive(Resource, Default, Debug)]
pub struct VehicleEngineFeed {
    classic_loops: Vec<ClassicEngineObservation>,
    classic_stops: Vec<i32>,
    classic_rev_cues: Vec<(i32, VehicleRevCue)>,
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
struct VehicleEmitterHandles {
    idle: Option<Entity>,
    /// `true` once `idle_path` failed to load from VFS, avoiding per-frame cache retries.
    idle_missing: bool,
    move_layer: Option<Entity>,
    /// `true` once we tried loading `move_path` and confirmed it is missing in the VFS, so we
    /// operate cleanly in single-layer mode without retrying every frame.
    move_missing: bool,
    /// Optional continuous track clatter or tyre roll loop emitter (`[audio] track_or_tyre_loop`).
    track_or_tyre: Option<Entity>,
    track_or_tyre_missing: bool,
    turret_spin: Option<Entity>,
    turret_missing: bool,
}

impl VehicleEmitterHandles {
    fn has_engine_emitters(&self) -> bool {
        self.idle.is_some() || self.move_layer.is_some() || self.track_or_tyre.is_some()
    }

    fn despawn_engine(&mut self, commands: &mut Commands) {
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

    fn despawn_turret(&mut self, commands: &mut Commands) {
        if let Some(e) = self.turret_spin.take() {
            despawn_sound(commands, e);
        }
    }

    fn despawn_all(&mut self, commands: &mut Commands) {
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
    handles: VehicleEmitterHandles,
    last_origin_et: glam::Vec3,
    last_hull_yaw: Option<f32>,
    last_turret_yaw: Option<f32>,
    last_range: f32,
    last_volume_scale: f32,
    last_mix: Option<EngineMixOutput>,
}

impl ActiveVehicleEngine {
    fn new(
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

    /// Active turret traverse loop ECS entity, if spawned.
    #[must_use]
    pub const fn turret_entity(&self) -> Option<Entity> {
        self.handles.turret_spin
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
    vehicles: HashMap<VehicleAudioKey, ActiveVehicleEngine>,
    last_listener_pos: Option<Vec3>,
    seen_scratch: HashSet<VehicleAudioKey>,
    remove_scratch: Vec<VehicleAudioKey>,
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

/// One frame's sampled kinematic snapshot for either a Native `ET_VEHICLE` or classic `ET_MOVER`.
struct FrameVehicleSample {
    key: VehicleAudioKey,
    is_classic: bool,
    spec: VehicleLoopSpec,
    tuning: EngineTuning,
    has_turret: bool,
    origin_et: glam::Vec3,
    vel_et: glam::Vec3,
    speed_qu: f32,
    hull_yaw: Option<f32>,
    turret_yaw: Option<f32>,
    vel_z: Option<f32>,
    active_demand: bool,
    destroyed: bool,
    server_move_hint: Option<bool>,
    volume_scale: f32,
    range: f32,
    enclosed_first_person: bool,
    is_local_vehicle: bool,
}

#[allow(clippy::too_many_arguments)]
fn spawn_vehicle_loop_emitter(
    commands: &mut Commands,
    handle: Handle<AudioSample>,
    pos: Vec3,
    range: f32,
    panning_threshold: f32,
    cutoff_hz: f32,
    speed: f64,
    start_offset_secs: f64,
    priority: SamplePriority,
    is_local_vehicle: bool,
) -> Entity {
    let player = SamplePlayer::new(handle)
        .with_volume(SeedlingVolume::UNITY_GAIN)
        .looping();
    let mut settings = PlaybackSettings::default().with_speed(speed);
    if start_offset_secs > 0.0 && start_offset_secs.is_finite() {
        settings = settings.with_play_from(PlayFrom::Seconds(start_offset_secs));
    }
    let transform = Transform::from_translation(pos);
    // Spawn at volume 0.0 so Firewheel smoothly ramps up from silence with zero start click.
    let effects = sample_effects![(
        et_vehicle_spatial_node(range, 0.0, panning_threshold, cutoff_hz, is_local_vehicle),
        SpatialScale(Vec3::ONE),
    )];
    commands
        .spawn((
            EffectsSpatialPool,
            transform,
            player,
            settings,
            priority,
            EmitterMuffleCutoff(cutoff_hz),
            effects,
        ))
        .id()
}

#[allow(clippy::too_many_arguments)]
fn spawn_vehicle_oneshot(
    commands: &mut Commands,
    loader: &mut SoundLoader<'_>,
    path: &str,
    pos: Vec3,
    volume: f32,
    range: f32,
    panning_threshold: f32,
    cutoff_hz: f32,
    speed: f64,
    listener_et: Option<glam::Vec3>,
    is_local_vehicle: bool,
) {
    if !is_local_vehicle && let Some(l_et) = listener_et {
        let cutoff = audible_cutoff_distance(range);
        if !pos.is_finite() || l_et.distance(bevy_to_et_pos(pos)) > cutoff {
            return;
        }
    }
    let Some(handle) = loader.load(path) else {
        return;
    };
    let priority = if is_local_vehicle {
        SamplePriority(100)
    } else {
        listener_et
            .filter(|_| pos.is_finite())
            .map(|l_et| spatial_sample_priority(l_et.distance(bevy_to_et_pos(pos)), range, volume))
            .unwrap_or_default()
    };
    let player = SamplePlayer::new(handle).with_volume(SeedlingVolume::UNITY_GAIN);
    let settings = PlaybackSettings::default().with_speed(speed);
    let transform = Transform::from_translation(pos);
    let effects = sample_effects![(
        et_vehicle_spatial_node(
            range,
            volume,
            panning_threshold,
            cutoff_hz,
            is_local_vehicle
        ),
        SpatialScale(Vec3::ONE),
    )];
    commands.spawn((
        EffectsSpatialPool,
        transform,
        player,
        settings,
        priority,
        EmitterMuffleCutoff(cutoff_hz),
        effects,
    ));
}

fn random_loop_phase_secs(loader: &mut SoundLoader<'_>, rng: &mut AudioRng, path: &str) -> f64 {
    let Some(dur_ms) = loader.duration_ms(path) else {
        return 0.0;
    };
    if !dur_ms.is_finite() || dur_ms <= 50.0 {
        return 0.0;
    }
    let frac = f64::from(rng.next_u32() % 10_000) / 10_000.0;
    (dur_ms * 0.001) * frac * 0.90
}

#[allow(clippy::too_many_arguments)]
fn update_emitter_params(
    entity: Entity,
    pos: Vec3,
    gain: f32,
    speed: f64,
    range: f32,
    panning_threshold: f32,
    cutoff_hz: f32,
    is_local_vehicle: bool,
    emitters: &mut Query<
        (
            &mut Transform,
            &mut PlaybackSettings,
            &mut EmitterMuffleCutoff,
            Option<&SampleEffects>,
        ),
        With<SamplePlayer>,
    >,
    spatial_nodes: &mut Query<&mut SpatialBasicNode>,
) -> bool {
    let Ok((mut tf, mut settings, mut muffle, effects)) = emitters.get_mut(entity) else {
        return false;
    };
    if pos.is_finite() && tf.translation != pos {
        tf.translation = pos;
    }
    if speed.is_finite() && (settings.speed - speed).abs() > 1e-4 {
        settings.speed = speed;
    }
    if cutoff_hz.is_finite() && (muffle.0 - cutoff_hz).abs() > 1.0 {
        muffle.0 = cutoff_hz;
    }
    if let Some(effects) = effects
        && let Ok(mut node) = spatial_nodes.get_effect_mut(effects)
    {
        let target_vol = linear_to_seedling_volume(gain);
        if (node.volume.linear() - target_vol.linear()).abs() > GAIN_UPDATE_EPS
            || (gain <= 1e-5 && node.volume != SeedlingVolume::SILENT)
        {
            node.volume = target_vol;
        }
        let target_pan = if is_local_vehicle {
            panning_threshold.min(0.25).clamp(0.0, 1.0)
        } else {
            panning_threshold.clamp(0.0, 1.0)
        };
        if (node.panning_threshold - target_pan).abs() > 1e-3 {
            node.panning_threshold = target_pan;
        }
        let target_att = if is_local_vehicle {
            et_local_vehicle_distance_attenuation()
        } else {
            et_vehicle_distance_attenuation(range)
        };
        if node.distance_attenuation != target_att {
            node.distance_attenuation = target_att;
        }
    }
    true
}

/// `PostUpdate` system driving continuous spatial engine, turret traverse, and suspension audio
/// for both Native drivable vehicles (`ET_VEHICLE`) and original W:ET scripted vehicles
/// (`ET_MOVER`).
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::type_complexity
)]
pub fn update_vehicle_engine_audio(
    mut commands: Commands,
    time: Option<Res<Time>>,
    session: Option<Res<ClientGameSession>>,
    client_defs: Option<Res<crate::render::vehicles::ClientVehicleDefs>>,
    live_frame: Option<Res<LiveFrame>>,
    mut feed: ResMut<VehicleEngineFeed>,
    mut audio: ResMut<VehicleEngineAudio>,
    mut loader: SoundLoader<'_>,
    mut rng: ResMut<AudioRng>,
    listeners: Query<
        &GlobalTransform,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut emitters: Query<
        (
            &mut Transform,
            &mut PlaybackSettings,
            &mut EmitterMuffleCutoff,
            Option<&SampleEffects>,
        ),
        With<SamplePlayer>,
    >,
    mut spatial_nodes: Query<&mut SpatialBasicNode>,
) {
    let dt = time
        .as_deref()
        .map_or(1.0 / 60.0, |t| t.delta_secs().clamp(0.0, 0.1));

    // Listener pose & smoothed velocity in Bevy Y-up space for Doppler and distance culling.
    let listener_pos_bevy = listeners
        .iter()
        .next()
        .map(|tf| tf.translation())
        .filter(|p| p.is_finite());
    let listener_vel_bevy = match (listener_pos_bevy, audio.last_listener_pos) {
        (Some(cur), Some(prev)) if dt > 1e-4 => {
            let delta = cur - prev;
            if delta.length_squared() > TELEPORT_DIST_SQ {
                Vec3::ZERO
            } else {
                delta / dt
            }
        }
        _ => Vec3::ZERO,
    };
    audio.last_listener_pos = listener_pos_bevy;
    let listener_et = listener_pos_bevy.map(bevy_to_et_pos);

    // Apply classic script revup / revdown nudges first.
    for (ent_num, cue) in feed.classic_rev_cues.drain(..) {
        if let Some(entry) = audio.vehicles.get_mut(&VehicleAudioKey::Classic(ent_num)) {
            entry.model.notify_script_rev(cue);
        }
    }

    // Track explicit `StopEntity` requests for classic movers.
    let stopped_classic: HashSet<i32> = feed.classic_stops.drain(..).collect();

    let mut samples: Vec<FrameVehicleSample> = Vec::new();
    let interpolated = session
        .as_deref()
        .map(|s| s.cgame.interpolated_entities())
        .unwrap_or(&[]);

    // 1. Collect Native drivable vehicles (`ET_VEHICLE`) at full render frame rate.
    if let Some(session) = session.as_deref()
        && session.cgame.interpolator.snap().is_some()
    {
        let registry = client_defs
            .as_deref()
            .map_or(&session.cgame.state.vehicle_defs, |d| &d.registry);
        let seated = session.cgame.prediction.seated_vehicle();
        let chase = match seated {
            Some(s) if s.role.is_driver() => {
                session.cgame.view.settings.third_person != 0
                    || !session.cgame.vehicle_driver_first_person
            }
            _ => session.cgame.view.settings.third_person != 0,
        };
        let render_time = live_frame
            .as_deref()
            .filter(|f| f.active)
            .map(|f| (f.cg_time_ms, f.cg_time_sub_ms));

        for ent in interpolated {
            if ent.e_type != ET_VEHICLE {
                continue;
            }
            let Some(net) = VehicleNetState::from_entity_state(&ent.state) else {
                continue;
            };
            let Some(def_id) = decode_vehicle_def_id(&net) else {
                continue;
            };
            let Some(def) = registry.get(def_id) else {
                continue;
            };
            let Some(veh_spec) = registry.get_spec(def_id) else {
                continue;
            };

            let local = seated.filter(|s| s.vehicle_entity_num == net.entity_num);
            let (
                origin_et,
                vel_et,
                speed_qu,
                hull_yaw,
                turret_yaw,
                destroyed,
                enclosed_fp,
                is_local,
            ) = if let Some(local) = local {
                let (chassis, _) = match render_time {
                    Some((time_ms, sub_ms)) => local.presentation_at(time_ms, sub_ms),
                    None => (
                        local.presentation.to.clone(),
                        local.presentation.suspension_to,
                    ),
                };
                let seat_enclosed = veh_spec
                    .seats
                    .get(usize::from(local.seat_index))
                    .is_some_and(|seat| !seat.exposed);
                let spd = chassis
                    .forward_speed()
                    .abs()
                    .max(chassis.velocity.truncate().length());
                (
                    chassis.origin,
                    chassis.velocity,
                    spd,
                    chassis.hull_angles.y,
                    chassis.turret_yaw,
                    chassis.destroyed || net.destroyed,
                    seat_enclosed && !chase,
                    true,
                )
            } else {
                let origin = if ent.origin.is_finite() {
                    ent.origin
                } else {
                    net.origin
                };
                let yaw = if ent.angles.is_finite() {
                    ent.angles.y
                } else {
                    net.hull_angles.y
                };
                let spd = net
                    .forward_speed
                    .abs()
                    .max(net.velocity.truncate().length());
                (
                    origin,
                    net.velocity,
                    spd,
                    yaw,
                    net.turret_yaw,
                    net.destroyed,
                    false,
                    false,
                )
            };

            if !origin_et.is_finite() {
                continue;
            }

            let active_demand = !destroyed && (net.occupied_count() > 0 || speed_qu > 8.0);
            let spec = VehicleLoopSpec::for_definition(def, veh_spec);
            let tuning = EngineTuning::for_definition(def, veh_spec);
            let has_turret = veh_spec.turret_slew_deg_per_sec > 0.0;
            samples.push(FrameVehicleSample {
                key: VehicleAudioKey::Native(net.entity_num),
                is_classic: false,
                spec,
                tuning,
                has_turret,
                origin_et,
                vel_et,
                speed_qu,
                hull_yaw: Some(hull_yaw),
                turret_yaw: has_turret.then_some(turret_yaw),
                vel_z: Some(vel_et.z),
                active_demand,
                destroyed,
                server_move_hint: None,
                volume_scale: 1.0,
                range: NATIVE_VEHICLE_ENGINE_RANGE,
                enclosed_first_person: enclosed_fp,
                is_local_vehicle: is_local,
            });
        }
    }

    // 2. Collect classic W:ET scripted vehicles (`ET_MOVER`) fed from `route_cgame_output_system`.
    // Deduplicate per entity (last observation wins if both server + TankEngineAudio wrote one).
    let mut classic_by_ent: HashMap<i32, ClassicEngineObservation> = HashMap::new();
    for obs in feed.classic_loops.drain(..) {
        if !stopped_classic.contains(&obs.entity_num) && obs.origin_et.is_finite() {
            classic_by_ent.insert(obs.entity_num, obs);
        }
    }
    for (ent_num, obs) in classic_by_ent {
        let interp = interpolated.iter().find(|e| e.number == ent_num);
        let origin_et = interp
            .map(|e| e.origin)
            .filter(|o| o.is_finite())
            .unwrap_or(obs.origin_et);
        let hull_yaw = interp.map(|e| e.angles.y).filter(|y| y.is_finite());

        let is_move_hint = obs.spec.is_move_hint;
        let tuning = obs.spec.archetype.tuning();
        samples.push(FrameVehicleSample {
            key: VehicleAudioKey::Classic(ent_num),
            is_classic: true,
            spec: obs.spec,
            tuning,
            has_turret: false,
            origin_et,
            vel_et: glam::Vec3::ZERO,
            speed_qu: 0.0,
            hull_yaw,
            turret_yaw: None,
            vel_z: None,
            active_demand: true,
            destroyed: false,
            server_move_hint: Some(is_move_hint),
            volume_scale: obs.volume,
            range: effective_range(obs.range),
            enclosed_first_person: false,
            is_local_vehicle: false,
        });
    }

    // Fast path when no vehicles are active or fading.
    if samples.is_empty() && audio.vehicles.is_empty() {
        return;
    }

    let VehicleEngineAudio {
        vehicles,
        seen_scratch,
        remove_scratch,
        ..
    } = &mut *audio;

    seen_scratch.clear();
    remove_scratch.clear();

    // 3. Process all vehicles seen this frame.
    for sample in samples {
        seen_scratch.insert(sample.key);
        let entry = vehicles.entry(sample.key).or_insert_with(|| {
            ActiveVehicleEngine::new(
                sample.spec.clone(),
                sample.tuning,
                sample.is_classic,
                sample.key.entity_num(),
                sample.origin_et,
                sample.range,
                sample.volume_scale,
            )
        });

        // Keep spec, tuning, and looping layer paths updated when definitions or classic loops
        // change.
        entry.model.set_tuning(sample.spec.archetype, sample.tuning);
        let engine_layers_changed = entry.spec.idle_path != sample.spec.idle_path
            || entry.spec.move_path != sample.spec.move_path
            || entry.spec.track_or_tyre_path != sample.spec.track_or_tyre_path;
        let turret_layer_changed = entry.spec.turret_spin_path != sample.spec.turret_spin_path;
        if engine_layers_changed || turret_layer_changed {
            entry.spec = sample.spec;
            if engine_layers_changed {
                entry.handles.idle_missing = false;
                entry.handles.move_missing = false;
                entry.handles.track_or_tyre_missing = false;
                entry.handles.despawn_engine(&mut commands);
            }
            if turret_layer_changed {
                entry.handles.turret_missing = false;
                entry.handles.despawn_turret(&mut commands);
            }
        } else {
            entry.spec.revup_path = sample.spec.revup_path;
            entry.spec.revdown_path = sample.spec.revdown_path;
            entry.spec.turret_stop_path = sample.spec.turret_stop_path;
            entry.spec.suspension_thump_path = sample.spec.suspension_thump_path;
        }
        entry.last_range = sample.range;
        entry.last_volume_scale = sample.volume_scale;

        // Derive displacement velocity & angular rates cleanly from previous frame pose.
        let delta_et = sample.origin_et - entry.last_origin_et;
        let teleported = !delta_et.is_finite() || delta_et.length_squared() > TELEPORT_DIST_SQ;
        let derived_vel_et = if !teleported && dt > 1e-4 {
            delta_et / dt
        } else {
            glam::Vec3::ZERO
        };
        let vel_et = if sample.is_classic {
            derived_vel_et
        } else if sample.vel_et.length_squared() > 1.0 {
            sample.vel_et
        } else {
            derived_vel_et
        };
        let speed_qu = if sample.is_classic {
            derived_vel_et.length()
        } else {
            sample.speed_qu.max(derived_vel_et.truncate().length())
        };
        let yaw_rate = match (sample.hull_yaw, entry.last_hull_yaw) {
            (Some(cur), Some(prev)) if !teleported && dt > 1e-4 => {
                let rate = shortest_deg_delta(prev, cur).abs() / dt;
                if rate < 360.0 { rate } else { 0.0 }
            }
            _ => 0.0,
        };
        let turret_yaw_rate = match (sample.turret_yaw, entry.last_turret_yaw) {
            (Some(cur), Some(prev)) if !teleported && dt > 1e-4 => {
                let rate = shortest_deg_delta(prev, cur).abs() / dt;
                if rate < 360.0 { rate } else { 0.0 }
            }
            _ => 0.0,
        };

        entry.last_origin_et = sample.origin_et;
        entry.last_hull_yaw = sample.hull_yaw;
        entry.last_turret_yaw = sample.turret_yaw;

        // Pivot-turning a tank in place counts as active engine demand too.
        let active_demand = sample.active_demand || (!sample.destroyed && yaw_rate > 6.0);

        let pos_bevy = et_to_bevy_pos(sample.origin_et);
        let vel_bevy = et_to_bevy_pos(vel_et);
        let doppler = if sample.is_local_vehicle {
            1.0
        } else if let Some(l_pos) = listener_pos_bevy {
            doppler_pitch_factor(
                l_pos.to_array(),
                listener_vel_bevy.to_array(),
                pos_bevy.to_array(),
                vel_bevy.to_array(),
            )
        } else {
            1.0
        };

        let mix = entry.model.tick(EngineTickInput {
            dt,
            active_demand,
            destroyed: sample.destroyed,
            speed_qu,
            yaw_rate_deg_per_sec: yaw_rate,
            server_move_hint: sample.server_move_hint,
            volume_scale: sample.volume_scale,
            enclosed_first_person: sample.enclosed_first_person,
            doppler_factor: doppler,
        });
        entry.last_mix = Some(mix);

        sync_engine_emitters(
            &mut commands,
            entry,
            pos_bevy,
            sample.range,
            mix,
            listener_et,
            sample.is_local_vehicle,
            &mut loader,
            &mut rng,
            &mut emitters,
            &mut spatial_nodes,
        );

        // Native transition one-shots (`revup` / `revdown`).
        let rev_pan = if sample.is_local_vehicle {
            mix.panning_threshold.min(0.25)
        } else {
            mix.panning_threshold
        };
        if mix.trigger_revup
            && let Some(path) = entry.spec.revup_path.as_deref()
        {
            spawn_vehicle_oneshot(
                &mut commands,
                &mut loader,
                path,
                pos_bevy,
                if sample.is_local_vehicle { 0.95 } else { 0.85 },
                sample.range,
                rev_pan,
                mix.muffle_cutoff_hz.max(8_000.0),
                1.0,
                listener_et,
                sample.is_local_vehicle,
            );
        } else if mix.trigger_revdown
            && let Some(path) = entry.spec.revdown_path.as_deref()
        {
            spawn_vehicle_oneshot(
                &mut commands,
                &mut loader,
                path,
                pos_bevy,
                if sample.is_local_vehicle { 0.90 } else { 0.80 },
                sample.range,
                rev_pan,
                mix.muffle_cutoff_hz.max(6_500.0),
                1.0,
                listener_et,
                sample.is_local_vehicle,
            );
        }

        // Turret traverse audio for any Native vehicle mounting a slewing main turret.
        if !sample.is_classic && sample.has_turret && entry.spec.turret_spin_path.is_some() {
            let turret_out = entry.turret.tick(
                dt,
                turret_yaw_rate,
                !sample.destroyed,
                sample.enclosed_first_person,
            );
            sync_turret_emitters(
                &mut commands,
                entry,
                pos_bevy + Vec3::new(0.0, 64.0, 0.0),
                turret_out,
                rev_pan,
                if sample.enclosed_first_person {
                    5_500.0
                } else {
                    NO_MUFFLE_CUTOFF_HZ
                },
                listener_et,
                sample.is_local_vehicle,
                &mut loader,
                &mut rng,
                &mut emitters,
                &mut spatial_nodes,
            );
        }

        // Suspension landing/bump thump (Native vehicles).
        if let Some(vel_z) = sample.vel_z
            && let Some((thump_gain, thump_speed)) =
                entry
                    .thump
                    .tick(dt, vel_z, !sample.destroyed && !teleported)
        {
            let thump_path = entry
                .spec
                .suspension_thump_path
                .as_deref()
                .unwrap_or(SOUND_VEHICLE_SUSPENSION_THUMP);
            spawn_vehicle_oneshot(
                &mut commands,
                &mut loader,
                thump_path,
                pos_bevy,
                thump_gain,
                SUSPENSION_THUMP_RANGE,
                rev_pan,
                2_200.0,
                thump_speed,
                listener_et,
                sample.is_local_vehicle,
            );
        }

        if mix.is_silent && entry.turret.is_silent() {
            entry.handles.despawn_all(&mut commands);
        }
    }

    // 4. Smoothly fade out any tracked vehicles that were not active this frame (e.g., classic
    //    `ET_MOVER` after `stopsound` or a vehicle leaving PVS / destroyed).
    for (&key, entry) in vehicles.iter_mut() {
        if seen_scratch.contains(&key) {
            continue;
        }
        // Keep fading classic movers glued to their hull if still interpolated.
        if let Some(ent) = interpolated.iter().find(|e| e.number == key.entity_num())
            && ent.origin.is_finite()
        {
            entry.last_origin_et = ent.origin;
        }
        let pos_bevy = et_to_bevy_pos(entry.last_origin_et);
        let explicit_stop =
            matches!(key, VehicleAudioKey::Classic(n) if stopped_classic.contains(&n));
        if explicit_stop {
            // Explicit `StopEntity`: skip handoff grace and begin smooth fade-out immediately.
            entry.model.force_stop();
        }

        let mix = entry.model.tick(EngineTickInput {
            dt,
            active_demand: false,
            destroyed: false,
            speed_qu: 0.0,
            yaw_rate_deg_per_sec: 0.0,
            server_move_hint: None,
            volume_scale: entry.last_volume_scale,
            enclosed_first_person: false,
            doppler_factor: 1.0,
        });
        entry.last_mix = Some(mix);

        sync_engine_emitters(
            &mut commands,
            entry,
            pos_bevy,
            entry.last_range,
            mix,
            listener_et,
            false,
            &mut loader,
            &mut rng,
            &mut emitters,
            &mut spatial_nodes,
        );

        let turret_out = entry.turret.tick(dt, 0.0, false, false);
        if entry.handles.turret_spin.is_some() {
            sync_turret_emitters(
                &mut commands,
                entry,
                pos_bevy + Vec3::new(0.0, 64.0, 0.0),
                turret_out,
                1.0,
                NO_MUFFLE_CUTOFF_HZ,
                listener_et,
                false,
                &mut loader,
                &mut rng,
                &mut emitters,
                &mut spatial_nodes,
            );
        }

        if mix.is_silent && turret_out.is_silent {
            entry.handles.despawn_all(&mut commands);
            remove_scratch.push(key);
        }
    }

    for key in remove_scratch.drain(..) {
        vehicles.remove(&key);
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_engine_emitters(
    commands: &mut Commands,
    entry: &mut ActiveVehicleEngine,
    pos_bevy: Vec3,
    range: f32,
    mix: EngineMixOutput,
    listener_et: Option<glam::Vec3>,
    is_local_vehicle: bool,
    loader: &mut SoundLoader<'_>,
    rng: &mut AudioRng,
    emitters: &mut Query<
        (
            &mut Transform,
            &mut PlaybackSettings,
            &mut EmitterMuffleCutoff,
            Option<&SampleEffects>,
        ),
        With<SamplePlayer>,
    >,
    spatial_nodes: &mut Query<&mut SpatialBasicNode>,
) {
    if mix.is_silent {
        entry.handles.despawn_engine(commands);
        return;
    }

    // Distance culling with hysteresis so distant vehicles do not consume spatial pool voices.
    let dist_et = listener_et.map(|l_et| l_et.distance(bevy_to_et_pos(pos_bevy)));
    let cutoff = audible_cutoff_distance(range);
    let in_range = is_local_vehicle
        || match (dist_et, entry.handles.has_engine_emitters()) {
            (Some(d), true) => d.is_finite() && d <= cutoff * VEHICLE_STOP_HYSTERESIS,
            (Some(d), false) => d.is_finite() && d <= cutoff,
            (None, _) => true,
        };
    if !in_range {
        entry.handles.despawn_engine(commands);
        return;
    }

    let priority = if is_local_vehicle {
        SamplePriority(100)
    } else {
        dist_et
            .map(|d| spatial_sample_priority(d, range, mix.idle_gain.max(mix.move_gain)))
            .unwrap_or_default()
    };
    let effective_pan = if is_local_vehicle {
        mix.panning_threshold.min(0.25)
    } else {
        mix.panning_threshold
    };

    // Ensure idle (primary) loop emitter is alive.
    let idle_single_layer = entry.spec.move_path.is_none() || entry.handles.move_missing;
    if let Some(idle_ent) = entry.handles.idle {
        let gain = if idle_single_layer {
            mix.single_gain
        } else {
            mix.idle_gain
        };
        let speed = if idle_single_layer {
            mix.move_speed
        } else {
            mix.idle_speed
        };
        if !update_emitter_params(
            idle_ent,
            pos_bevy,
            gain,
            speed,
            range,
            effective_pan,
            mix.muffle_cutoff_hz,
            is_local_vehicle,
            emitters,
            spatial_nodes,
        ) {
            entry.handles.idle = None;
        }
    }
    if entry.handles.idle.is_none() && !entry.handles.idle_missing {
        if let Some(handle) = loader.load(&entry.spec.idle_path) {
            let phase = random_loop_phase_secs(loader, rng, &entry.spec.idle_path);
            let ent = spawn_vehicle_loop_emitter(
                commands,
                handle,
                pos_bevy,
                range,
                effective_pan,
                mix.muffle_cutoff_hz,
                if idle_single_layer {
                    mix.move_speed
                } else {
                    mix.idle_speed
                },
                phase,
                priority,
                is_local_vehicle,
            );
            entry.handles.idle = Some(ent);
        } else {
            entry.handles.idle_missing = true;
        }
    }

    // Ensure move (load) loop emitter is alive when a paired move WAV exists.
    if let Some(move_path) = entry.spec.move_path.as_deref()
        && !entry.handles.move_missing
    {
        let move_gain = if entry.handles.idle_missing {
            mix.single_gain
        } else {
            mix.move_gain
        };
        if let Some(move_ent) = entry.handles.move_layer
            && !update_emitter_params(
                move_ent,
                pos_bevy,
                move_gain,
                mix.move_speed,
                range,
                effective_pan,
                mix.muffle_cutoff_hz,
                is_local_vehicle,
                emitters,
                spatial_nodes,
            )
        {
            entry.handles.move_layer = None;
        }
        if entry.handles.move_layer.is_none() {
            if let Some(handle) = loader.load(move_path) {
                let phase = random_loop_phase_secs(loader, rng, move_path);
                let ent = spawn_vehicle_loop_emitter(
                    commands,
                    handle,
                    pos_bevy,
                    range,
                    effective_pan,
                    mix.muffle_cutoff_hz,
                    mix.move_speed,
                    phase,
                    priority,
                    is_local_vehicle,
                );
                entry.handles.move_layer = Some(ent);
            } else {
                // Paired move WAV absent in VFS: fall back gracefully to single-layer modulation.
                entry.handles.move_missing = true;
            }
        }
    }

    // Ensure optional continuous track-clatter / tyre-roll loop emitter is alive when declared in
    // `[audio] track_or_tyre_loop` (#168).
    if let Some(roll_path) = entry.spec.track_or_tyre_path.as_deref()
        && !entry.handles.track_or_tyre_missing
    {
        if let Some(roll_ent) = entry.handles.track_or_tyre
            && !update_emitter_params(
                roll_ent,
                pos_bevy,
                mix.surface_roll_gain,
                mix.surface_roll_speed,
                range,
                effective_pan,
                mix.muffle_cutoff_hz,
                is_local_vehicle,
                emitters,
                spatial_nodes,
            )
        {
            entry.handles.track_or_tyre = None;
        }
        if entry.handles.track_or_tyre.is_none() && mix.surface_roll_gain > GAIN_UPDATE_EPS {
            if let Some(handle) = loader.load(roll_path) {
                let phase = random_loop_phase_secs(loader, rng, roll_path);
                let ent = spawn_vehicle_loop_emitter(
                    commands,
                    handle,
                    pos_bevy,
                    range,
                    effective_pan,
                    mix.muffle_cutoff_hz,
                    mix.surface_roll_speed,
                    phase,
                    priority,
                    is_local_vehicle,
                );
                entry.handles.track_or_tyre = Some(ent);
            } else {
                entry.handles.track_or_tyre_missing = true;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_turret_emitters(
    commands: &mut Commands,
    entry: &mut ActiveVehicleEngine,
    pos_bevy: Vec3,
    turret_out: TurretAudioOutput,
    panning_threshold: f32,
    cutoff_hz: f32,
    listener_et: Option<glam::Vec3>,
    is_local_vehicle: bool,
    loader: &mut SoundLoader<'_>,
    rng: &mut AudioRng,
    emitters: &mut Query<
        (
            &mut Transform,
            &mut PlaybackSettings,
            &mut EmitterMuffleCutoff,
            Option<&SampleEffects>,
        ),
        With<SamplePlayer>,
    >,
    spatial_nodes: &mut Query<&mut SpatialBasicNode>,
) {
    if turret_out.trigger_stop {
        let stop_path = entry
            .spec
            .turret_stop_path
            .as_deref()
            .unwrap_or(SOUND_TANK_TURRET_STOP);
        spawn_vehicle_oneshot(
            commands,
            loader,
            stop_path,
            pos_bevy,
            0.35,
            TURRET_AUDIO_RANGE,
            panning_threshold,
            cutoff_hz,
            1.0,
            listener_et,
            is_local_vehicle,
        );
    }

    if turret_out.is_silent {
        entry.handles.despawn_turret(commands);
        return;
    }

    let dist_et = listener_et.map(|l_et| l_et.distance(bevy_to_et_pos(pos_bevy)));
    let cutoff = audible_cutoff_distance(TURRET_AUDIO_RANGE);
    let in_range = is_local_vehicle
        || match (dist_et, entry.handles.turret_spin.is_some()) {
            (Some(d), true) => d.is_finite() && d <= cutoff * VEHICLE_STOP_HYSTERESIS,
            (Some(d), false) => d.is_finite() && d <= cutoff,
            (None, _) => true,
        };
    if !in_range {
        entry.handles.despawn_turret(commands);
        return;
    }

    if let Some(spin_ent) = entry.handles.turret_spin
        && !update_emitter_params(
            spin_ent,
            pos_bevy,
            turret_out.spin_gain,
            turret_out.spin_speed,
            TURRET_AUDIO_RANGE,
            panning_threshold,
            cutoff_hz,
            is_local_vehicle,
            emitters,
            spatial_nodes,
        )
    {
        entry.handles.turret_spin = None;
    }
    if entry.handles.turret_spin.is_none() && !entry.handles.turret_missing {
        let spin_path = entry
            .spec
            .turret_spin_path
            .as_deref()
            .unwrap_or(SOUND_TANK_TURRET_SPIN);
        if let Some(handle) = loader.load(spin_path) {
            let phase = random_loop_phase_secs(loader, rng, spin_path);
            let priority = if is_local_vehicle {
                SamplePriority(95)
            } else {
                dist_et
                    .map(|d| spatial_sample_priority(d, TURRET_AUDIO_RANGE, turret_out.spin_gain))
                    .unwrap_or_default()
            };
            let ent = spawn_vehicle_loop_emitter(
                commands,
                handle,
                pos_bevy,
                TURRET_AUDIO_RANGE,
                panning_threshold,
                cutoff_hz,
                turret_out.spin_speed,
                phase,
                priority,
                is_local_vehicle,
            );
            entry.handles.turret_spin = Some(ent);
        } else {
            entry.handles.turret_missing = true;
        }
    }
}
