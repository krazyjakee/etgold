//! `PostUpdate` system turning native far noise cues and delayed distant loud sounds into
//! speed-of-sound-delayed one-shots and far engine loops on [`DistantSpatialPool`].

use std::borrow::Cow;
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
    DISTANT_MIN_AUDIBLE_GAIN, DistantDedupKind, LineOfSight, SourceView, burst_offsets,
    covered_by_snapshot, far_cutoff_hz, far_distance_gain, far_engine_cutoff_hz, far_engine_gain,
    far_engine_speed, glide_toward, oneshot_level, oneshot_profile, oneshot_sample,
    probe_distant_los, propagation_delay_secs,
};
use crate::audio::buses::{DistantSpatialPool, linear_to_seedling_volume};
use crate::audio::channels::et_local_vehicle_distance_attenuation;
use crate::audio::playback::{EmitterMuffleCutoff, SoundLoader, despawn_sound, sample_effect_mut};
use crate::audio::reverb::EnclosureCache;
use crate::audio::scripts::AudioRng;
use crate::audio::vehicle_engine::{SOUND_TANK_MOVE, VehicleLoopSpec};
use crate::bridge::ClientGameSession;
use crate::render::MapCollision;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;
use crate::render::vehicles::ClientVehicleDefs;

/// `entityType_t` of a player.
const ET_PLAYER: i32 = 1;
/// Far engine loops kept playing at once (the loudest win).
pub(crate) const MAX_FAR_ENGINES: usize = 6;
/// A far engine with no refresh cue for this long fades out (server refresh is 0.9 s).
const ENGINE_TIMEOUT_SECS: f64 = 2.4;
/// Far engines tracked at most (stale and quiet ones are dropped first).
const MAX_TRACKED_ENGINES: usize = 32;
/// Gain smoothing rate (1/s) of far engine loops.
const ENGINE_GAIN_RATE: f32 = 3.0;
/// Glide rate (1/s) of a far engine toward its latest quantized cue position.
const ENGINE_GLIDE_RATE: f32 = 1.5;
/// Pending one-shots kept at most (lowest-priority dropped first).
pub(crate) const MAX_QUEUED_SHOTS: usize = 48;
/// One-shots started per frame at most.
pub(crate) const MAX_SHOT_SPAWNS_PER_FRAME: usize = 4;
/// Maximum BSP LOS probes spent on native `FarNoise` cues per frame.
const MAX_NATIVE_LOS_PROBES_PER_FRAME: usize = 6;
/// A due one-shot this late (seconds) is dropped instead of played.
const MAX_SHOT_LATENESS_SECS: f64 = 0.5;
/// Far gains below this are not worth a voice.
const MIN_AUDIBLE_GAIN: f32 = DISTANT_MIN_AUDIBLE_GAIN;
/// Stereo width of far sounds (`1.0` = full ET separation).
const FAR_PANNING: f32 = 0.8;
/// Voice priority of far engine loops: a steady bed that distant one-shots never steal.
const ENGINE_LOOP_PRIORITY: SamplePriority = SamplePriority(60);
/// Height (Quake units) above a hull origin the engine is heard from.
const ENGINE_HEIGHT: f32 = 40.0;
/// Priority boost added to explosions and cannons when ranking queued/due distant shots so
/// bursts of small arms never evict a distant blast.
pub(crate) const EXPLOSION_PRIORITY_BOOST: f32 = 0.25;
/// Bidirectional deduplication window (seconds) between snapshot-driven distant sounds and
/// Native `FarNoise` cues (covers `GUNFIRE_WINDOW_SECS` plus frame jitter).
const DEDUP_WINDOW_SECS: f64 = 0.55;
/// Spatial deduplication radius (Quake units) between quantized `FarNoise` origins (256 u grid)
/// and local snapshot event origins.
const DEDUP_RADIUS_SQ: f32 = 512.0 * 512.0;
/// Maximum recent deduplication entries retained.
const MAX_RECENT_DEDUP: usize = 64;
/// Minimum spacing (seconds) between local snapshot distant gunfire shots from the same emitter
/// so rapid automatic fire stays rhythmic without saturating the distant queue.
const LOCAL_GUNFIRE_COOLDOWN_SECS: f64 = 0.085;
/// Minimum spacing (seconds) between near-coincident local explosion / cannon / world cues.
const LOCAL_BLAST_COOLDOWN_SECS: f64 = 0.05;
/// Spatial radius (Quake units) for entity-less local cooldown deduplication.
const LOCAL_COOLDOWN_RADIUS_SQ: f32 = 192.0 * 192.0;
/// Maximum local cooldown entries tracked at once.
const MAX_LOCAL_COOLDOWNS: usize = 128;

/// Marker on far engine loop emitters.
#[derive(Component, Debug, Clone, Copy)]
pub struct DistantEngineEmitter;

/// A far one-shot waiting for its sound to arrive.
#[derive(Debug, Clone)]
pub(crate) struct ScheduledShot {
    pub(crate) at_secs: f64,
    pub(crate) path: Cow<'static, str>,
    pub(crate) fallback_path: Option<Cow<'static, str>>,
    pub(crate) pos_et: glam::Vec3,
    pub(crate) gain: f32,
    pub(crate) cutoff_hz: f32,
    pub(crate) speed: f64,
    pub(crate) priority_boost: f32,
}

/// Origin pipeline of a scheduled distant event (used for bidirectional deduplication).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DistantSource {
    NativeFarNoise,
    LocalSpatial,
}

#[derive(Debug, Clone, Copy)]
struct RecentDistantEvent {
    at_secs: f64,
    kind: DistantDedupKind,
    source_entity: Option<i32>,
    pos_et: glam::Vec3,
    origin: DistantSource,
}

#[derive(Debug, Clone, Copy)]
struct LocalCooldown {
    at_secs: f64,
    kind: DistantDedupKind,
    source_entity: Option<i32>,
    pos_et: glam::Vec3,
}

/// Request from `audio/playback` to queue a delayed distant version of a culled loud spatial
/// sound.
#[derive(Debug, Clone)]
pub(crate) struct LocalDistantRequest {
    pub(crate) kind: DistantDedupKind,
    pub(crate) entity_num: Option<i32>,
    pub(crate) path: Cow<'static, str>,
    pub(crate) fallback_path: Option<Cow<'static, str>>,
    pub(crate) pos_et: glam::Vec3,
    pub(crate) gain: f32,
    pub(crate) cutoff_hz: f32,
    pub(crate) delay_secs: f32,
    pub(crate) priority_boost: f32,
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

fn matches_dedup(
    a_kind: DistantDedupKind,
    a_ent: Option<i32>,
    a_pos: glam::Vec3,
    b_kind: DistantDedupKind,
    b_ent: Option<i32>,
    b_pos: glam::Vec3,
) -> bool {
    if a_kind != b_kind {
        return false;
    }
    if let (Some(ea), Some(eb)) = (a_ent, b_ent) {
        if ea == eb {
            return true;
        }
        if a_kind == DistantDedupKind::Gunfire {
            return false;
        }
    }
    a_pos.distance_squared(b_pos) <= DEDUP_RADIUS_SQ
}

/// Distant combat / far engine audio state.
#[derive(Resource, Debug, Default)]
pub struct DistantAudio {
    last_snapshot_time: Option<i32>,
    /// Far noise temp entities of the last handled snapshot.
    present: HashMap<i32, CueKey>,
    scratch: HashMap<i32, CueKey>,
    queue: Vec<ScheduledShot>,
    recent: Vec<RecentDistantEvent>,
    local_cooldowns: Vec<LocalCooldown>,
    engines: HashMap<i32, FarEngine>,
}

impl DistantAudio {
    /// Clears pending delayed distant one-shots and deduplication state (e.g. on map restart or
    /// disconnect) without touching active vehicle engine bookkeeping.
    pub(crate) fn clear_pending(&mut self) {
        self.queue.clear();
        self.recent.clear();
        self.local_cooldowns.clear();
    }

    fn reset_session(&mut self, commands: &mut Commands) {
        self.last_snapshot_time = None;
        self.present.clear();
        for engine in self.engines.values_mut() {
            if let Some(e) = engine.emitter.take() {
                despawn_sound(commands, e);
            }
        }
        self.engines.clear();
    }

    fn prune_tracking(&mut self, now: f64) {
        self.recent
            .retain(|e| now >= e.at_secs && now - e.at_secs <= DEDUP_WINDOW_SECS);
        self.local_cooldowns
            .retain(|e| now >= e.at_secs && now - e.at_secs <= 1.0);
    }

    fn record_recent(
        &mut self,
        origin: DistantSource,
        kind: DistantDedupKind,
        source_entity: Option<i32>,
        pos_et: glam::Vec3,
        now: f64,
    ) {
        self.prune_tracking(now);
        self.recent.push(RecentDistantEvent {
            at_secs: now,
            kind,
            source_entity,
            pos_et,
            origin,
        });
        if self.recent.len() > MAX_RECENT_DEDUP {
            let excess = self.recent.len() - MAX_RECENT_DEDUP;
            self.recent.drain(0..excess);
        }
    }

    fn record_local_cooldown(
        &mut self,
        kind: DistantDedupKind,
        source_entity: Option<i32>,
        pos_et: glam::Vec3,
        now: f64,
    ) {
        self.prune_tracking(now);
        if let Some(existing) = self.local_cooldowns.iter_mut().find(|e| {
            e.kind == kind
                && match (source_entity, e.source_entity) {
                    (Some(a), Some(b)) => a == b,
                    _ => pos_et.distance_squared(e.pos_et) <= LOCAL_COOLDOWN_RADIUS_SQ,
                }
        }) {
            existing.at_secs = now;
            existing.pos_et = pos_et;
            return;
        }
        self.local_cooldowns.push(LocalCooldown {
            at_secs: now,
            kind,
            source_entity,
            pos_et,
        });
        if self.local_cooldowns.len() > MAX_LOCAL_COOLDOWNS {
            let excess = self.local_cooldowns.len() - MAX_LOCAL_COOLDOWNS;
            self.local_cooldowns.drain(0..excess);
        }
    }

    fn push_shot(&mut self, shot: ScheduledShot) {
        self.queue.push(shot);
        if self.queue.len() > MAX_QUEUED_SHOTS {
            self.queue.sort_by(|a, b| {
                (b.gain + b.priority_boost).total_cmp(&(a.gain + a.priority_boost))
            });
            self.queue.truncate(MAX_QUEUED_SHOTS);
        }
    }

    /// Returns `true` if a Native `FarNoise` cue already scheduled a matching distant sound
    /// within [`DEDUP_WINDOW_SECS`].
    #[must_use]
    pub(crate) fn is_duplicate_of_native(
        &self,
        kind: DistantDedupKind,
        entity_num: Option<i32>,
        pos_et: glam::Vec3,
        now: f64,
    ) -> bool {
        self.recent.iter().any(|e| {
            e.origin == DistantSource::NativeFarNoise
                && now >= e.at_secs
                && now - e.at_secs <= DEDUP_WINDOW_SECS
                && matches_dedup(kind, entity_num, pos_et, e.kind, e.source_entity, e.pos_et)
        })
    }

    /// Returns `true` if a local snapshot loud sound already scheduled a matching distant sound
    /// within [`DEDUP_WINDOW_SECS`].
    #[must_use]
    pub(crate) fn is_duplicate_of_local(
        &self,
        kind: DistantDedupKind,
        entity_num: Option<i32>,
        pos_et: glam::Vec3,
        now: f64,
    ) -> bool {
        self.recent.iter().any(|e| {
            e.origin == DistantSource::LocalSpatial
                && now >= e.at_secs
                && now - e.at_secs <= DEDUP_WINDOW_SECS
                && matches_dedup(kind, entity_num, pos_et, e.kind, e.source_entity, e.pos_et)
        })
    }

    /// Returns `true` if the same emitter (or blast spot) already scheduled a local distant sound
    /// within its per-category cooldown window.
    #[must_use]
    pub(crate) fn is_on_local_cooldown(
        &self,
        kind: DistantDedupKind,
        entity_num: Option<i32>,
        pos_et: glam::Vec3,
        now: f64,
    ) -> bool {
        let cooldown = match kind {
            DistantDedupKind::Gunfire => LOCAL_GUNFIRE_COOLDOWN_SECS,
            DistantDedupKind::Explosion
            | DistantDedupKind::Cannon
            | DistantDedupKind::LoudWorld => LOCAL_BLAST_COOLDOWN_SECS,
        };
        self.local_cooldowns.iter().any(|e| {
            e.kind == kind
                && now >= e.at_secs
                && now - e.at_secs < cooldown
                && match (entity_num, e.source_entity) {
                    (Some(a), Some(b)) => a == b,
                    _ => pos_et.distance_squared(e.pos_et) <= LOCAL_COOLDOWN_RADIUS_SQ,
                }
        })
    }

    /// Schedules a delayed distant one-shot from a culled local/snapshot spatial sound, applying
    /// Native deduplication, per-source cooldowns, subtle pitch/gain variation, and bounded queue
    /// budgeting. Returns `true` if queued.
    pub(crate) fn schedule_local_oneshot(
        &mut self,
        req: LocalDistantRequest,
        rng: &mut AudioRng,
        now: f64,
    ) -> bool {
        if !req.pos_et.is_finite()
            || !req.gain.is_finite()
            || req.gain < MIN_AUDIBLE_GAIN
            || !req.cutoff_hz.is_finite()
            || !req.delay_secs.is_finite()
        {
            return false;
        }
        if self.is_duplicate_of_native(req.kind, req.entity_num, req.pos_et, now)
            || self.is_on_local_cooldown(req.kind, req.entity_num, req.pos_et, now)
        {
            return false;
        }
        let arrive = now + f64::from(req.delay_secs.max(0.0));
        let gain = (req.gain * (0.93 + 0.07 * rng.crandom())).clamp(0.0, 1.0);
        let speed = 1.0 + 0.03 * f64::from(rng.crandom());
        self.push_shot(ScheduledShot {
            at_secs: arrive,
            path: req.path,
            fallback_path: req.fallback_path,
            pos_et: req.pos_et,
            gain,
            cutoff_hz: req.cutoff_hz,
            speed,
            priority_boost: req.priority_boost,
        });
        self.record_recent(
            DistantSource::LocalSpatial,
            req.kind,
            req.entity_num,
            req.pos_et,
            now,
        );
        self.record_local_cooldown(req.kind, req.entity_num, req.pos_et, now);
        true
    }

    /// Schedules a Native [`FarNoise`] one-shot cue (with bidirectional dedup against local
    /// snapshot distant sounds). Returns `true` if queued.
    pub(crate) fn schedule_native_oneshot(
        &mut self,
        rng: &mut AudioRng,
        cue: &FarNoise,
        view: SourceView,
        occluded: bool,
        listener_et: glam::Vec3,
        now: f64,
    ) -> bool {
        let distance = listener_et.distance(cue.origin);
        if !distance.is_finite() || covered_by_snapshot(cue.kind, distance, view) {
            return false;
        }
        let Some(dedup_kind) = DistantDedupKind::from_far_noise_kind(cue.kind) else {
            return false;
        };
        if self.is_duplicate_of_local(dedup_kind, cue.source, cue.origin, now) {
            return false;
        }
        let Some(path) = oneshot_sample(cue) else {
            return false;
        };
        let (reference, range) = oneshot_profile(cue.kind);
        let gain =
            far_distance_gain(distance, reference, range) * oneshot_level(cue.kind, cue.intensity);
        if gain < MIN_AUDIBLE_GAIN {
            return false;
        }
        let cutoff_hz = far_cutoff_hz(distance, reference, range, occluded);
        let arrive = now + f64::from(propagation_delay_secs(distance));
        let priority_boost = match cue.kind {
            FarNoiseKind::Explosion | FarNoiseKind::Cannon => EXPLOSION_PRIORITY_BOOST,
            FarNoiseKind::Gunfire | FarNoiseKind::Engine => 0.0,
        };
        let offsets = if cue.kind == FarNoiseKind::Gunfire {
            burst_offsets(cue.intensity)
        } else {
            vec![0.0]
        };
        for offset in offsets {
            let jitter = 0.02 * rng.crandom();
            self.push_shot(ScheduledShot {
                at_secs: arrive + f64::from((offset + jitter).max(0.0)),
                path: Cow::Borrowed(path),
                fallback_path: None,
                pos_et: cue.origin,
                gain: gain * (0.9 + 0.1 * rng.crandom()),
                cutoff_hz,
                speed: 1.0 + 0.04 * f64::from(rng.crandom()),
                priority_boost,
            });
        }
        self.record_recent(
            DistantSource::NativeFarNoise,
            dedup_kind,
            cue.source,
            cue.origin,
            now,
        );
        true
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn queued_len(&self) -> usize {
        self.queue.len()
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn queued_shots(&self) -> &[ScheduledShot] {
        &self.queue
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

/// Inserts `(num, gain)` into `top`, keeping the stack array sorted descending by gain and
/// bounded to [`MAX_FAR_ENGINES`] entries without heap allocation.
pub(crate) fn insert_top_far_engine(
    top: &mut [Option<(i32, f32)>; MAX_FAR_ENGINES],
    num: i32,
    gain: f32,
) {
    let Some(pos) = top.iter().position(|slot| match *slot {
        None => true,
        Some((_, g)) => gain.total_cmp(&g).is_gt(),
    }) else {
        return;
    };
    top[pos..].rotate_right(1);
    top[pos] = Some((num, gain));
}

/// What our snapshot shows of entity `num`.
fn source_view(entities: &[EntityState], num: Option<i32>) -> SourceView {
    let Some(num) = num else {
        return SourceView::Hidden;
    };
    match entities
        .binary_search_by_key(&num, |e| e.number)
        .ok()
        .map(|idx| entities[idx].e_type)
    {
        Some(ET_PLAYER) => SourceView::Player,
        Some(ET_VEHICLE) => SourceView::Vehicle,
        _ => SourceView::Hidden,
    }
}

/// `PostUpdate`: play native far noise cues and delayed distant loud sounds as lowpassed,
/// speed-of-sound-delayed one-shots, and keep far engine loops for vehicles out of near-engine
/// earshot.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn update_distant_audio(
    mut commands: Commands,
    time: Option<Res<Time>>,
    session: Option<Res<ClientGameSession>>,
    client_defs: Option<Res<ClientVehicleDefs>>,
    collision: Option<Res<MapCollision>>,
    mut enclosure_cache: Option<ResMut<EnclosureCache>>,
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
    let (now, dt) = time.as_deref().map_or((0.0, 1.0 / 60.0), |t| {
        (t.elapsed_secs_f64(), t.delta_secs().clamp(0.0, 0.1))
    });
    let listener_et = listeners
        .iter()
        .next()
        .map(|tf| bevy_to_et_pos(tf.translation()))
        .filter(|p| p.is_finite());

    // 1. New native far noise cues in a new snapshot.
    if let Some(session) = session.as_deref() {
        if let Some(snap) = session.cgame.interpolator.snap()
            && state.last_snapshot_time != Some(snap.server_time)
        {
            state.last_snapshot_time = Some(snap.server_time);
            let local_client = snap.player_state.client_num;
            let clip = collision.as_deref().and_then(|c| c.clip.as_ref());
            let mut listener_enclosed = None;
            let mut los_probes = MAX_NATIVE_LOS_PROBES_PER_FRAME;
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
                    let occluded = if let Some(clip) = clip
                        && los_probes > 0
                    {
                        los_probes -= 1;
                        let enc = *listener_enclosed.get_or_insert_with(|| {
                            enclosure_cache
                                .as_deref_mut()
                                .map_or(0.0, |c| c.listener_enclosed(clip, listener))
                        });
                        matches!(
                            probe_distant_los(clip, listener, cue.origin, enc),
                            LineOfSight::OccludedOutdoor | LineOfSight::OccludedIndoor
                        )
                    } else {
                        view == SourceView::Hidden
                    };
                    state.schedule_native_oneshot(&mut rng, &cue, view, occluded, listener, now);
                }
            }
            std::mem::swap(&mut state.present, &mut state.scratch);
        }
    } else if state.last_snapshot_time.is_some() || !state.engines.is_empty() {
        state.reset_session(&mut commands);
    }

    // 2. One-shots whose sound has arrived (both native `FarNoise` and delayed local loud sounds).
    if !state.queue.is_empty() {
        state
            .queue
            .retain(|shot| now - shot.at_secs <= MAX_SHOT_LATENESS_SECS);
        let mut spawned = 0;
        while spawned < MAX_SHOT_SPAWNS_PER_FRAME {
            let Some((best_idx, _)) = state
                .queue
                .iter()
                .enumerate()
                .filter(|(_, s)| s.at_secs <= now)
                .max_by(|(_, a), (_, b)| {
                    (a.gain + a.priority_boost).total_cmp(&(b.gain + b.priority_boost))
                })
            else {
                break;
            };
            let shot = state.queue.swap_remove(best_idx);
            let handle = if let Some(fallback) = shot.fallback_path.as_deref() {
                loader
                    .load_optional(shot.path.as_ref())
                    .or_else(|| loader.load(fallback))
            } else {
                loader.load(shot.path.as_ref())
            };
            if let Some(handle) = handle {
                spawn_far_oneshot(&mut commands, handle, &shot);
                spawned += 1;
            }
        }
    }

    // 3. Far engine loops.
    let Some(session) = session.as_deref() else {
        return;
    };
    if state.engines.is_empty() {
        return;
    }
    let interpolated = session.cgame.interpolated_entities();
    for (&num, engine) in &mut state.engines {
        engine.in_snapshot = false;
        if let Ok(idx) = interpolated.binary_search_by_key(&num, |e| e.number) {
            let e = &interpolated[idx];
            if e.e_type == ET_VEHICLE && e.origin.is_finite() {
                engine.in_snapshot = true;
                engine.pos_et = e.origin;
            }
        }
    }

    // Loudest engines get voices; the rest are silenced (stack-ranked, zero heap allocs).
    let min_voice_gain = MIN_AUDIBLE_GAIN * 0.5;
    let gain_alpha = 1.0 - (-ENGINE_GAIN_RATE * dt).exp();
    let mut top: [Option<(i32, f32)>; MAX_FAR_ENGINES] = [None; MAX_FAR_ENGINES];
    for (&num, engine) in &mut state.engines {
        if !engine.in_snapshot {
            engine.pos_et = glide_toward(engine.pos_et, engine.target_et, dt, ENGINE_GLIDE_RATE);
        }
        let timed_out = now - engine.last_cue_secs > ENGINE_TIMEOUT_SECS;
        let target = match listener_et {
            Some(l) if !timed_out => {
                far_engine_gain(l.distance(engine.pos_et), engine.load, engine.in_snapshot)
            }
            _ => 0.0,
        };
        engine.gain += (target - engine.gain) * gain_alpha;
        if !engine.gain.is_finite() {
            engine.gain = 0.0;
        }
        if engine.gain >= min_voice_gain {
            insert_top_far_engine(&mut top, num, engine.gain);
        }
    }

    state.engines.retain(|num, engine| {
        let timed_out = now - engine.last_cue_secs > ENGINE_TIMEOUT_SECS;
        let is_voiced = top
            .iter()
            .any(|slot| matches!(slot, Some((n, _)) if n == num));
        if !is_voiced {
            if let Some(e) = engine.emitter.take() {
                despawn_sound(&mut commands, e);
            }
            // Forget a vehicle once it has gone quiet for good.
            return !(timed_out && engine.gain < min_voice_gain);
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
