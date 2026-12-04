//! `PostUpdate` system turning native far noise cues into distant one-shots and far engine loops.

use std::collections::HashMap;

use bevy::prelude::*;
use bevy_seedling::firewheel::nodes::sampler::PlayFrom;
use bevy_seedling::prelude::{
    AudioSample, PlaybackSettings, SampleEffects, SamplePlayer, SamplePriority, SpatialBasicNode,
    SpatialListener3D, SpatialScale, Volume as SeedlingVolume,
};
use bevy_seedling::sample_effects;
use etgold_cgame::CGameModule;
use etgold_net::far_noise::{FarNoise, FarNoiseKind, is_far_noise_entity};
use etgold_net::vehicle_defs::vehicle_def_id_from_wire_u8;
use etgold_net::{ET_VEHICLE, EntityState};
use etgold_physics::VehicleDefId;

use super::model::{
    SourceView, burst_offsets, covered_by_snapshot, far_cutoff_hz, far_distance_gain,
    far_engine_cutoff_hz, far_engine_gain, far_engine_speed, glide_toward, oneshot_level,
    oneshot_profile, oneshot_sample, propagation_delay_secs,
};
use crate::audio::buses::{DistantSpatialPool, linear_to_seedling_volume};
use crate::audio::channels::et_local_vehicle_distance_attenuation;
use crate::audio::playback::{EmitterMuffleCutoff, SoundLoader, despawn_sound, sample_effect_mut};
use crate::audio::scripts::AudioRng;
use crate::audio::vehicle_engine::{SOUND_TANK_MOVE, VehicleLoopSpec};
use crate::bridge::ClientGameSession;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;
use crate::render::vehicles::ClientVehicleDefs;

/// `entityType_t` of a player.
const ET_PLAYER: i32 = 1;
/// Far engine loops kept playing at once (the loudest win).
const MAX_FAR_ENGINES: usize = 6;
/// A far engine with no refresh cue for this long fades out (server refresh is 0.9 s).
const ENGINE_TIMEOUT_SECS: f64 = 2.4;
/// Far engines tracked at most (stale and quiet ones are dropped first).
const MAX_TRACKED_ENGINES: usize = 32;
/// Gain smoothing rate (1/s) of far engine loops.
const ENGINE_GAIN_RATE: f32 = 3.0;
/// Glide rate (1/s) of a far engine toward its latest quantized cue position.
const ENGINE_GLIDE_RATE: f32 = 1.5;
/// Pending one-shots kept at most (quietest dropped first).
const MAX_QUEUED_SHOTS: usize = 48;
/// One-shots started per frame at most.
const MAX_SHOT_SPAWNS_PER_FRAME: usize = 4;
/// A due one-shot this late (seconds) is dropped instead of played.
const MAX_SHOT_LATENESS_SECS: f64 = 0.5;
/// Far gains below this are not worth a voice.
const MIN_AUDIBLE_GAIN: f32 = 0.01;
/// Stereo width of far sounds (`1.0` = full ET separation).
const FAR_PANNING: f32 = 0.8;
/// Voice priority of far engine loops: a steady bed that distant one-shots never steal.
const ENGINE_LOOP_PRIORITY: SamplePriority = SamplePriority(60);
/// Height (Quake units) above a hull origin the engine is heard from.
const ENGINE_HEIGHT: f32 = 40.0;

/// Marker on far engine loop emitters.
#[derive(Component, Debug, Clone, Copy)]
pub struct DistantEngineEmitter;

/// A far one-shot waiting for its sound to arrive.
#[derive(Debug, Clone, Copy)]
struct ScheduledShot {
    at_secs: f64,
    path: &'static str,
    pos_et: glam::Vec3,
    gain: f32,
    cutoff_hz: f32,
    speed: f64,
}

/// A vehicle heard through far engine cues.
#[derive(Debug)]
struct FarEngine {
    target_et: glam::Vec3,
    pos_et: glam::Vec3,
    load: u8,
    path: String,
    last_cue_secs: f64,
    gain: f32,
    /// The vehicle is in our snapshot this frame (its near loop may be playing).
    in_snapshot: bool,
    emitter: Option<Entity>,
    missing: bool,
}

/// Identity of a far noise temp entity, to fire each cue once while it stays in snapshots.
type CueKey = (i32, i32, i32, [u32; 3]);

fn cue_key(es: &EntityState) -> CueKey {
    let o = es.pos.tr_base;
    (
        es.event_parm,
        es.other_entity_num,
        es.weapon,
        [o.x.to_bits(), o.y.to_bits(), o.z.to_bits()],
    )
}

/// Distant combat / far engine audio state.
#[derive(Resource, Debug, Default)]
pub struct DistantAudio {
    last_snapshot_time: Option<i32>,
    /// Far noise temp entities of the last handled snapshot.
    present: HashMap<i32, CueKey>,
    scratch: HashMap<i32, CueKey>,
    queue: Vec<ScheduledShot>,
    engines: HashMap<i32, FarEngine>,
}

impl DistantAudio {
    fn reset(&mut self, commands: &mut Commands) {
        self.last_snapshot_time = None;
        self.present.clear();
        self.queue.clear();
        for engine in self.engines.values_mut() {
            if let Some(e) = engine.emitter.take() {
                despawn_sound(commands, e);
            }
        }
        self.engines.clear();
    }
}

/// Far engine emitter view: transform, playback speed, lowpass, and its effect chain.
type FarEmitterQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut PlaybackSettings,
        &'static mut EmitterMuffleCutoff,
        Option<&'static SampleEffects>,
    ),
    With<DistantEngineEmitter>,
>;

fn far_spatial_node(gain: f32, cutoff_hz: f32) -> SpatialBasicNode {
    let mut node = SpatialBasicNode {
        // Gain and air absorption are computed here; the node only pans.
        distance_attenuation: et_local_vehicle_distance_attenuation(),
        panning_threshold: FAR_PANNING,
        muffle_cutoff_hz: cutoff_hz,
        ..SpatialBasicNode::default()
    };
    node.set_volume_linear(if gain.is_finite() {
        gain.clamp(0.0, 1.0)
    } else {
        0.0
    });
    node
}

fn priority_for(gain: f32) -> SamplePriority {
    SamplePriority((gain * 100.0).round().clamp(0.0, 100.0) as i32)
}

fn spawn_far_oneshot(commands: &mut Commands, handle: Handle<AudioSample>, shot: &ScheduledShot) {
    commands.spawn((
        DistantSpatialPool,
        Transform::from_translation(et_to_bevy_pos(shot.pos_et)),
        SamplePlayer::new(handle).with_volume(SeedlingVolume::UNITY_GAIN),
        PlaybackSettings::default().with_speed(shot.speed),
        priority_for(shot.gain),
        EmitterMuffleCutoff(shot.cutoff_hz),
        sample_effects![(
            far_spatial_node(shot.gain, shot.cutoff_hz),
            SpatialScale(Vec3::ONE)
        )],
    ));
}

/// Engine loop of a vehicle definition wire id: its move loop (else idle loop), or the stock
/// tank move loop when the definition is unknown.
fn engine_loop_path(
    session: &ClientGameSession,
    defs: Option<&ClientVehicleDefs>,
    wire: u8,
) -> String {
    let registry = defs.map_or(&session.cgame.state.vehicle_defs, |d| &d.registry);
    vehicle_def_id_from_wire_u8(wire)
        .map(VehicleDefId)
        .and_then(|id| Some((registry.get(id)?, registry.get_spec(id)?)))
        .map(|(def, spec)| {
            let spec = VehicleLoopSpec::for_definition(def, spec);
            spec.move_path.unwrap_or(spec.idle_path)
        })
        .unwrap_or_else(|| SOUND_TANK_MOVE.to_owned())
}

/// What our snapshot shows of entity `num`.
fn source_view(entities: &[EntityState], num: Option<i32>) -> SourceView {
    let Some(num) = num else {
        return SourceView::Hidden;
    };
    match entities.iter().find(|e| e.number == num).map(|e| e.e_type) {
        Some(ET_PLAYER) => SourceView::Player,
        Some(ET_VEHICLE) => SourceView::Vehicle,
        _ => SourceView::Hidden,
    }
}

/// Queue the distant one-shot(s) a cue stands for.
fn schedule_oneshot(
    queue: &mut Vec<ScheduledShot>,
    rng: &mut AudioRng,
    cue: &FarNoise,
    view: SourceView,
    listener_et: glam::Vec3,
    now: f64,
) {
    let distance = listener_et.distance(cue.origin);
    if !distance.is_finite() || covered_by_snapshot(cue.kind, distance, view) {
        return;
    }
    let Some(path) = oneshot_sample(cue) else {
        return;
    };
    let (reference, range) = oneshot_profile(cue.kind);
    let gain =
        far_distance_gain(distance, reference, range) * oneshot_level(cue.kind, cue.intensity);
    if gain < MIN_AUDIBLE_GAIN {
        return;
    }
    let cutoff_hz = far_cutoff_hz(distance, reference, range, view == SourceView::Hidden);
    let arrive = now + f64::from(propagation_delay_secs(distance));
    let offsets = if cue.kind == FarNoiseKind::Gunfire {
        burst_offsets(cue.intensity)
    } else {
        vec![0.0]
    };
    for offset in offsets {
        let jitter = 0.02 * rng.crandom();
        queue.push(ScheduledShot {
            at_secs: arrive + f64::from((offset + jitter).max(0.0)),
            path,
            pos_et: cue.origin,
            gain: gain * (0.9 + 0.1 * rng.crandom()),
            cutoff_hz,
            speed: 1.0 + 0.04 * f64::from(rng.crandom()),
        });
    }
    if queue.len() > MAX_QUEUED_SHOTS {
        queue.sort_by(|a, b| b.gain.total_cmp(&a.gain));
        queue.truncate(MAX_QUEUED_SHOTS);
    }
}

/// `PostUpdate`: play native far noise cues (distant gunfire, explosions, cannon) as delayed,
/// lowpassed one-shots and keep far engine loops for vehicles out of near-engine earshot.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn update_distant_audio(
    mut commands: Commands,
    time: Option<Res<Time>>,
    session: Option<Res<ClientGameSession>>,
    client_defs: Option<Res<ClientVehicleDefs>>,
    mut state: ResMut<DistantAudio>,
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
    mut emitters: FarEmitterQuery<'_, '_>,
    mut spatial_nodes: Query<&mut SpatialBasicNode>,
) {
    let state = &mut *state;
    let Some(session) = session.as_deref() else {
        if state.last_snapshot_time.is_some() || !state.engines.is_empty() {
            state.reset(&mut commands);
        }
        return;
    };
    let (now, dt) = time.as_deref().map_or((0.0, 1.0 / 60.0), |t| {
        (t.elapsed_secs_f64(), t.delta_secs().clamp(0.0, 0.1))
    });
    let listener_et = listeners
        .iter()
        .next()
        .map(|tf| bevy_to_et_pos(tf.translation()))
        .filter(|p| p.is_finite());

    // 1. New far noise cues in a new snapshot.
    if let Some(snap) = session.cgame.interpolator.snap()
        && state.last_snapshot_time != Some(snap.server_time)
    {
        state.last_snapshot_time = Some(snap.server_time);
        let local_client = snap.player_state.client_num;
        state.scratch.clear();
        for es in snap.entities.iter().filter(|e| is_far_noise_entity(e)) {
            let key = cue_key(es);
            state.scratch.insert(es.number, key);
            if state.present.get(&es.number) == Some(&key) {
                continue;
            }
            let Some(cue) = FarNoise::from_entity_state(es) else {
                continue;
            };
            if cue.source == Some(local_client) {
                continue;
            }
            if cue.kind == FarNoiseKind::Engine {
                let Some(source) = cue.source else {
                    continue;
                };
                if let Some(engine) = state.engines.get_mut(&source) {
                    engine.target_et = cue.origin;
                    engine.load = cue.intensity;
                    engine.last_cue_secs = now;
                } else if state.engines.len() < MAX_TRACKED_ENGINES {
                    state.engines.insert(
                        source,
                        FarEngine {
                            target_et: cue.origin,
                            pos_et: cue.origin,
                            load: cue.intensity,
                            path: engine_loop_path(
                                session,
                                client_defs.as_deref(),
                                cue.vehicle_def_wire_id,
                            ),
                            last_cue_secs: now,
                            gain: 0.0,
                            in_snapshot: false,
                            emitter: None,
                            missing: false,
                        },
                    );
                }
            } else if let Some(listener) = listener_et {
                let view = source_view(&snap.entities, cue.source);
                schedule_oneshot(&mut state.queue, &mut rng, &cue, view, listener, now);
            }
        }
        std::mem::swap(&mut state.present, &mut state.scratch);
    }

    // 2. One-shots whose sound has arrived.
    if !state.queue.is_empty() {
        let mut spawned = 0;
        let mut idx = 0;
        while idx < state.queue.len() {
            let shot = state.queue[idx];
            if shot.at_secs > now {
                idx += 1;
                continue;
            }
            if now - shot.at_secs > MAX_SHOT_LATENESS_SECS {
                state.queue.swap_remove(idx);
                continue;
            }
            if spawned >= MAX_SHOT_SPAWNS_PER_FRAME {
                idx += 1;
                continue;
            }
            state.queue.swap_remove(idx);
            if let Some(handle) = loader.load(shot.path) {
                spawn_far_oneshot(&mut commands, handle, &shot);
                spawned += 1;
            }
        }
    }

    // 3. Far engine loops.
    if state.engines.is_empty() {
        return;
    }
    let interpolated = session.cgame.interpolated_entities();
    for (&num, engine) in &mut state.engines {
        let live = interpolated
            .iter()
            .find(|e| e.number == num && e.e_type == ET_VEHICLE)
            .map(|e| e.origin)
            .filter(|o| o.is_finite());
        engine.in_snapshot = live.is_some();
        engine.pos_et = match live {
            Some(origin) => origin,
            None => glide_toward(engine.pos_et, engine.target_et, dt, ENGINE_GLIDE_RATE),
        };
        let timed_out = now - engine.last_cue_secs > ENGINE_TIMEOUT_SECS;
        let target = match listener_et {
            Some(l) if !timed_out => {
                far_engine_gain(l.distance(engine.pos_et), engine.load, live.is_some())
            }
            _ => 0.0,
        };
        engine.gain += (target - engine.gain) * (1.0 - (-ENGINE_GAIN_RATE * dt).exp());
        if !engine.gain.is_finite() {
            engine.gain = 0.0;
        }
    }

    // Loudest engines get voices; the rest are silenced.
    let mut ranked: Vec<(i32, f32)> = state.engines.iter().map(|(&n, e)| (n, e.gain)).collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    let voiced: Vec<i32> = ranked
        .iter()
        .take(MAX_FAR_ENGINES)
        .filter(|&&(_, g)| g >= MIN_AUDIBLE_GAIN * 0.5)
        .map(|&(n, _)| n)
        .collect();

    state.engines.retain(|num, engine| {
        let timed_out = now - engine.last_cue_secs > ENGINE_TIMEOUT_SECS;
        if !voiced.contains(num) {
            if let Some(e) = engine.emitter.take() {
                despawn_sound(&mut commands, e);
            }
            // Forget a vehicle once it has gone quiet for good.
            return !(timed_out && engine.gain < MIN_AUDIBLE_GAIN * 0.5);
        }
        let distance = listener_et.map_or(f32::INFINITY, |l| l.distance(engine.pos_et));
        let cutoff_hz = far_engine_cutoff_hz(distance, !engine.in_snapshot);
        let speed = far_engine_speed(engine.load);
        let pos = et_to_bevy_pos(engine.pos_et + glam::Vec3::new(0.0, 0.0, ENGINE_HEIGHT));
        if let Some(entity) = engine.emitter {
            match emitters.get_mut(entity) {
                Ok((mut tf, mut settings, mut muffle, effects)) => {
                    if pos.is_finite() {
                        tf.translation = pos;
                    }
                    if (settings.speed - speed).abs() > 1e-3 {
                        settings.speed = speed;
                    }
                    if (muffle.0 - cutoff_hz).abs() > 1.0 {
                        muffle.0 = cutoff_hz;
                    }
                    if let Some(effects) = effects
                        && let Some(mut node) = sample_effect_mut(&mut spatial_nodes, effects)
                    {
                        let vol = linear_to_seedling_volume(engine.gain.clamp(0.0, 1.0));
                        if (node.volume.linear() - vol.linear()).abs() > 1e-3 {
                            node.volume = vol;
                        }
                    }
                }
                Err(_) => engine.emitter = None,
            }
        }
        if engine.emitter.is_none() && !engine.missing {
            if let Some(handle) = loader.load(&engine.path) {
                let phase = loader
                    .duration_ms(&engine.path)
                    .filter(|ms| ms.is_finite() && *ms > 50.0)
                    .map_or(0.0, |ms| {
                        ms * 0.001 * 0.9 * f64::from(rng.next_u32() % 10_000) / 10_000.0
                    });
                let mut settings = PlaybackSettings::default().with_speed(speed);
                if phase > 0.0 {
                    settings = settings.with_play_from(PlayFrom::Seconds(phase));
                }
                let entity = commands
                    .spawn((
                        DistantSpatialPool,
                        DistantEngineEmitter,
                        Transform::from_translation(pos),
                        SamplePlayer::new(handle)
                            .with_volume(SeedlingVolume::UNITY_GAIN)
                            .looping(),
                        settings,
                        ENGINE_LOOP_PRIORITY,
                        EmitterMuffleCutoff(cutoff_hz),
                        sample_effects![(
                            far_spatial_node(engine.gain, cutoff_hz),
                            SpatialScale(Vec3::ONE)
                        )],
                    ))
                    .id();
                engine.emitter = Some(entity);
            } else {
                engine.missing = true;
            }
        }
        true
    });
}
