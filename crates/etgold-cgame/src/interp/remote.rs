//! Per-entity adaptive smoothing of sparsely updated remote players and vehicles (#184).
//!
//! An ETGold Native server sends distant entities at a reduced, interest-managed cadence and
//! carries their last state forward unchanged in the snapshots in between. Snapshot-pair
//! interpolation then holds such an entity for several snapshots and jumps on its next update.
//! [`RemoteMotionTracks`] instead keeps the last few *distinct* received states of every
//! `ET_PLAYER` / `ET_VEHICLE` with their own timestamps and evaluates them:
//!
//! - between the two received states bracketing the render time: cubic Hermite through the
//!   networked `trDelta` velocities across sparse gaps, linear across dense (per-snapshot) ones;
//! - with an extra interpolation delay adapted to the entity's measured update interval, so a
//!   low-rate entity is normally still interpolated rather than extrapolated;
//! - past the newest state by bounded velocity extrapolation, blending the correction of an
//!   update that arrives while extrapolating in over [`CORRECTION_BLEND_MS`] instead of snapping.
//!
//! Hull angles and vehicle articulation (turret, steering, top MG) follow the same timeline.
//!
//! Stock ET:Legacy / 2.60b servers refresh every entity in every snapshot, so the tracks are only
//! applied once the snapshot stream shows a Native-only signature ([`has_native_signature`]);
//! stock behaviour is unchanged.

use std::collections::HashMap;

use etgold_net::{EntityState, Snapshot, TrajectoryType, decode_entity_vehicle_def_id};
use glam::Vec3;

use super::{lerp_angles, normalize_angle_360, shortest_angle_delta};
use crate::bg_public::{EF_TELEPORT_BIT, ET_PLAYER, ET_VEHICLE};

/// Time over which a late update's correction is blended in (ms).
const CORRECTION_BLEND_MS: f64 = 150.0;
/// Largest extra interpolation delay granted to a low-rate entity (ms).
const MAX_EXTRA_DELAY_MS: f64 = 150.0;
/// Longest velocity extrapolation past the newest received state (ms) before holding.
const MAX_EXTRAPOLATE_MS: f64 = 250.0;
/// Received states kept per entity.
const MAX_SAMPLES: usize = 4;
/// Assumed update / snapshot interval before any is measured: one snapshot at 20 Hz (ms).
const DEFAULT_INTERVAL_MS: f32 = 50.0;
/// Time over which an entity's extra delay moves to a new target (ms): its rendered time runs
/// slightly slow or fast meanwhile instead of jumping when its update rate changes (tiers).
const DELAY_SLEW_MS: f64 = 750.0;
/// Snapshot gaps longer than this (ms) are hitches, not the snapshot rate.
const MAX_SNAPSHOT_GAP_MS: i32 = 250;
/// Weight of the newest gap in the update-interval moving average.
const INTERVAL_EMA_WEIGHT: f32 = 0.25;
/// Gaps longer than this (ms) are idle periods, not an update cadence.
const MAX_CADENCE_GAP_MS: i32 = 600;
/// A trajectory time older than this relative to its snapshot (ms) is not a sample time.
const MAX_SAMPLE_AGE_MS: i32 = 1000;
/// Gaps up to this long (ms) are interpolated linearly, exactly like snapshot-pair lerp.
const DENSE_GAP_MS: f64 = 75.0;
/// `g_smoothClients` extrapolation window of stock ET:Legacy players (ms); Native carries of
/// throttled players use a longer one.
const STOCK_SMOOTH_CLIENTS_MS: i32 = 50;
/// Speed (u/s) beyond twice the networked velocity a tracked entity may cover between two
/// received states before the jump is treated as a warp.
const WARP_SLACK_SPEED: f32 = 400.0;
/// Distance (units) always allowed between two received states.
const WARP_SLACK_DIST: f32 = 128.0;
/// Stock `MAX_CLIENTS`: player bodies above it only exist on Native servers.
const STOCK_MAX_CLIENTS: i32 = 64;
/// Native `MAX_CLIENTS_NATIVE`.
const NATIVE_MAX_CLIENTS: i32 = 128;
/// Stock `MAX_GENTITIES`: entity numbers at or above it only exist on Native servers.
const STOCK_MAX_GENTITIES: i32 = 1024;

/// Whether `snap` carries something only an ETGold Native server sends: a drivable vehicle, a
/// player body in Native client slots `64..128`, an entity number past stock `MAX_GENTITIES`,
/// or a throttled player carried forward as a long `TR_LINEAR_STOP` extrapolation.
#[must_use]
pub(super) fn has_native_signature(snap: &Snapshot) -> bool {
    snap.entities.iter().any(|e| {
        e.number >= STOCK_MAX_GENTITIES
            || decode_entity_vehicle_def_id(e).is_some()
            || (e.e_type == ET_PLAYER
                && ((STOCK_MAX_CLIENTS..NATIVE_MAX_CLIENTS).contains(&e.number)
                    || (e.pos.tr_type == TrajectoryType::LinearStop
                        && e.pos.tr_duration > STOCK_SMOOTH_CLIENTS_MS)))
    })
}

/// Number of direct-indexed track slots covering all Native client entity numbers (`0..128`).
const DIRECT_TRACK_SLOTS: usize = NATIVE_MAX_CLIENTS as usize;

/// One distinct received state of a tracked entity.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct MotionSample {
    /// Server time (ms) the state describes.
    time: i32,
    origin: Vec3,
    velocity: Vec3,
    /// Hull / view angles `[pitch, yaw, roll]` (`apos.trBase`).
    angles: Vec3,
    /// `ET_VEHICLE` `es.angles`: `[turret_pitch, turret_yaw, steer_angle]`.
    turret: Vec3,
    /// `ET_VEHICLE` `es.angles2`: `[top_mg_pitch, top_mg_yaw, wheel_spin]`.
    top_mg: Vec3,
}

/// Decaying pose offset captured when a fresh sample arrives while extrapolating, keeping the
/// rendered pose continuous across both late arrivals and subsequent on-time snapshots.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CorrectionOffset {
    /// Track-local evaluation time (`render_ms - delay`) when the offset was captured.
    start_ms: f64,
    origin: Vec3,
    /// Shortest signed angle deltas `[pitch, yaw, roll]` in degrees.
    angles: Vec3,
    turret: Vec3,
    top_mg: (f32, f32),
}

/// Outcome of inserting a sample into a [`MotionTrack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushOutcome {
    /// Out-of-order sample ignored.
    Ignored,
    /// Sample appended (or replaced same-timestamp tip) continuously.
    Pushed,
    /// Discontinuous warp detected; track history was reset to the new sample.
    Warped,
}

/// Networked fields that change with every fresh update but not with a carry (byte-identical or
/// re-timed as a `TR_LINEAR_STOP` extrapolation of the same base and velocity).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct SampleKey {
    pos_base: Vec3,
    pos_delta: Vec3,
    apos_base: Vec3,
    angles: Vec3,
    angles2: Vec3,
}

impl SampleKey {
    fn of(ent: &EntityState) -> Self {
        Self {
            pos_base: ent.pos.tr_base,
            pos_delta: ent.pos.tr_delta,
            apos_base: ent.apos.tr_base,
            angles: ent.angles,
            angles2: ent.angles2,
        }
    }
}

/// Evaluated pose of a tracked entity at a render time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct RemotePose {
    pub origin: Vec3,
    pub velocity: Vec3,
    /// Smoothly interpolated physical velocity (`trDelta`), or zero when held past extrapolation.
    pub physical_velocity: Vec3,
    pub angles: Vec3,
    pub turret: Vec3,
    /// Top MG `[pitch, yaw]` (`es.angles2.x/y`); wheel spin is left to the snapshot.
    pub top_mg_pitch_yaw: (f32, f32),
}

#[derive(Debug, Clone)]
struct MotionTrack {
    /// Ascending by `time`, active prefix `samples[..sample_len as usize]`.
    samples: [MotionSample; MAX_SAMPLES],
    sample_len: u8,
    /// Moving average of the gap between received states (ms).
    interval_ms: f32,
    e_type: i32,
    teleport_bit: i32,
    key: SampleKey,
    /// Server time of the latest snapshot that contained the entity.
    seen_time: i32,
    /// Extra delay slewing from `delay_from_ms` to `delay_to_ms` since `delay_change_ms`
    /// (client render time).
    delay_from_ms: f64,
    delay_to_ms: f64,
    delay_change_ms: f64,
    /// Active decaying offset from a late sample arrival, if any.
    correction: Option<CorrectionOffset>,
}

impl Default for MotionTrack {
    fn default() -> Self {
        Self {
            samples: [MotionSample::default(); MAX_SAMPLES],
            sample_len: 0,
            interval_ms: DEFAULT_INTERVAL_MS,
            e_type: 0,
            teleport_bit: 0,
            key: SampleKey::default(),
            seen_time: i32::MIN,
            delay_from_ms: 0.0,
            delay_to_ms: 0.0,
            delay_change_ms: 0.0,
            correction: None,
        }
    }
}

impl MotionTrack {
    #[inline]
    fn samples_slice(&self) -> &[MotionSample] {
        &self.samples[..usize::from(self.sample_len)]
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.sample_len == 0
    }

    #[inline]
    fn last_sample(&self) -> Option<MotionSample> {
        let len = usize::from(self.sample_len);
        (len > 0).then(|| self.samples[len - 1])
    }

    #[inline]
    fn push_sample(&mut self, sample: MotionSample) {
        let len = usize::from(self.sample_len);
        if len < MAX_SAMPLES {
            self.samples[len] = sample;
            self.sample_len += 1;
        } else {
            self.samples.copy_within(1..MAX_SAMPLES, 0);
            self.samples[MAX_SAMPLES - 1] = sample;
        }
    }

    fn reset(&mut self, e_type: i32, teleport_bit: i32) {
        self.sample_len = 0;
        self.interval_ms = DEFAULT_INTERVAL_MS;
        self.e_type = e_type;
        self.teleport_bit = teleport_bit;
        self.key = SampleKey::default();
        self.delay_from_ms = 0.0;
        self.delay_to_ms = 0.0;
        self.correction = None;
    }

    /// Extra interpolation delay at client render time `render_ms`.
    fn delay_at(&self, render_ms: f64) -> f64 {
        let t = ((render_ms - self.delay_change_ms) / DELAY_SLEW_MS).clamp(0.0, 1.0);
        let delay = self.delay_from_ms + (self.delay_to_ms - self.delay_from_ms) * t;
        if delay.is_finite() { delay } else { 0.0 }
    }

    /// Retarget the extra delay to how much sparser this entity's updates are than the
    /// snapshot stream (bounded by [`MAX_EXTRA_DELAY_MS`]), slewing from its current value.
    fn retarget_delay(&mut self, render_ms: f64, snap_interval_ms: f32) {
        let target = f64::from(self.interval_ms - snap_interval_ms).clamp(0.0, MAX_EXTRA_DELAY_MS);
        self.delay_from_ms = self.delay_at(render_ms);
        self.delay_to_ms = target;
        self.delay_change_ms = render_ms;
    }

    fn push(&mut self, sample: MotionSample) -> PushOutcome {
        if let Some(last) = self.last_sample() {
            if sample.time < last.time {
                return PushOutcome::Ignored;
            }
            if sample.time == last.time {
                self.sample_len = self.sample_len.saturating_sub(1);
            } else {
                let gap = sample.time - last.time;
                let max_speed = last.velocity.length().max(sample.velocity.length());
                let warp_limit =
                    (max_speed * 2.0 + WARP_SLACK_SPEED) * gap as f32 * 0.001 + WARP_SLACK_DIST;
                if sample.origin.distance(last.origin) > warp_limit {
                    // Moved further than it possibly could (respawn, teleport without
                    // `EF_TELEPORT_BIT`): cut instead of sliding across the map.
                    self.sample_len = 0;
                    self.correction = None;
                    self.push_sample(sample);
                    return PushOutcome::Warped;
                }
                if gap <= MAX_CADENCE_GAP_MS {
                    self.interval_ms += (gap as f32 - self.interval_ms) * INTERVAL_EMA_WEIGHT;
                } else if last.velocity.length_squared() < 1.0 {
                    // Idle entity that started moving: it stood still until about one update
                    // interval ago, not for the whole idle gap.
                    let hold_time = sample.time - (self.interval_ms.round() as i32).max(1);
                    if hold_time > last.time {
                        self.push_sample(MotionSample {
                            time: hold_time,
                            ..last
                        });
                    }
                }
            }
        }
        self.push_sample(sample);
        PushOutcome::Pushed
    }

    fn evaluate_raw(&self, render_ms: f64) -> Option<RemotePose> {
        let samples = self.samples_slice();
        let newest = samples.last()?;
        let pose = if render_ms >= f64::from(newest.time) {
            extrapolate(newest, render_ms)
        } else if render_ms <= f64::from(samples[0].time) {
            extrapolate(&samples[0], render_ms)
        } else {
            let idx = samples
                .windows(2)
                .position(|w| render_ms < f64::from(w[1].time))?;
            interpolate(&samples[idx], &samples[idx + 1], render_ms)
        };
        let finite = pose.origin.is_finite()
            && pose.velocity.is_finite()
            && pose.physical_velocity.is_finite()
            && pose.angles.is_finite()
            && pose.turret.is_finite()
            && pose.top_mg_pitch_yaw.0.is_finite()
            && pose.top_mg_pitch_yaw.1.is_finite();
        finite.then_some(pose)
    }

    fn evaluate(&self, render_ms: f64) -> Option<RemotePose> {
        let mut pose = self.evaluate_raw(render_ms)?;
        if let Some(c) = self.correction
            && render_ms < c.start_ms + CORRECTION_BLEND_MS
        {
            let t = ((render_ms - c.start_ms) / CORRECTION_BLEND_MS).clamp(0.0, 1.0);
            let remain = (1.0 - smoothstep(t)) as f32;
            if remain > 0.0 {
                pose.origin += c.origin * remain;
                pose.angles = Vec3::new(
                    normalize_angle_360(pose.angles.x + c.angles.x * remain),
                    normalize_angle_360(pose.angles.y + c.angles.y * remain),
                    normalize_angle_360(pose.angles.z + c.angles.z * remain),
                );
                pose.turret += c.turret * remain;
                pose.top_mg_pitch_yaw = (
                    pose.top_mg_pitch_yaw.0 + c.top_mg.0 * remain,
                    pose.top_mg_pitch_yaw.1 + c.top_mg.1 * remain,
                );
            }
        }
        let finite = pose.origin.is_finite()
            && pose.velocity.is_finite()
            && pose.physical_velocity.is_finite()
            && pose.angles.is_finite()
            && pose.turret.is_finite()
            && pose.top_mg_pitch_yaw.0.is_finite()
            && pose.top_mg_pitch_yaw.1.is_finite();
        finite.then_some(pose)
    }
}

fn smoothstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `from + shortest_delta(from, to) * frac`, keeping `from`'s range (no `[0, 360)` wrap).
fn lerp_angle_raw(from: f32, to: f32, frac: f32) -> f32 {
    from + shortest_angle_delta(from, to) * frac
}

fn pose_of(s: &MotionSample, origin: Vec3, velocity: Vec3) -> RemotePose {
    RemotePose {
        origin,
        velocity,
        physical_velocity: velocity,
        angles: Vec3::new(
            normalize_angle_360(s.angles.x),
            normalize_angle_360(s.angles.y),
            normalize_angle_360(s.angles.z),
        ),
        turret: s.turret,
        top_mg_pitch_yaw: (s.top_mg.x, s.top_mg.y),
    }
}

/// Bounded velocity extrapolation of `s` (holds before its time and after
/// [`MAX_EXTRAPOLATE_MS`]).
fn extrapolate(s: &MotionSample, render_ms: f64) -> RemotePose {
    let ahead_ms = (render_ms - f64::from(s.time)).clamp(0.0, MAX_EXTRAPOLATE_MS);
    let origin = s.origin + s.velocity * (ahead_ms * 0.001) as f32;
    let velocity = if render_ms >= f64::from(s.time) && ahead_ms < MAX_EXTRAPOLATE_MS {
        s.velocity
    } else {
        Vec3::ZERO
    };
    pose_of(s, origin, velocity)
}

/// Interpolate between received states `a` and `b` (`a.time <= render_ms < b.time`).
fn interpolate(a: &MotionSample, b: &MotionSample, render_ms: f64) -> RemotePose {
    let span_ms = f64::from(b.time - a.time).max(1.0);
    let frac = ((render_ms - f64::from(a.time)) / span_ms).clamp(0.0, 1.0) as f32;
    let dt = (span_ms * 0.001) as f32;
    let chord = (b.origin - a.origin) / dt;
    // Hermite through the networked velocities only when they agree with the displacement
    // (a collision or an unflagged warp would otherwise overshoot).
    let tolerance = chord.length() + 100.0;
    let hermite = span_ms > DENSE_GAP_MS
        && (a.velocity - chord).length() <= tolerance
        && (b.velocity - chord).length() <= tolerance;
    let (origin, velocity) = if hermite {
        let (s, s2, s3) = (frac, frac * frac, frac * frac * frac);
        let origin = a.origin * (2.0 * s3 - 3.0 * s2 + 1.0)
            + a.velocity * (dt * (s3 - 2.0 * s2 + s))
            + b.origin * (3.0 * s2 - 2.0 * s3)
            + b.velocity * (dt * (s3 - s2));
        let velocity = (a.origin * (6.0 * s2 - 6.0 * s)
            + a.velocity * (dt * (3.0 * s2 - 4.0 * s + 1.0))
            + b.origin * (6.0 * s - 6.0 * s2)
            + b.velocity * (dt * (3.0 * s2 - 2.0 * s)))
            / dt;
        (origin, velocity)
    } else {
        (a.origin.lerp(b.origin, frac), chord)
    };
    RemotePose {
        origin,
        velocity,
        physical_velocity: a.velocity.lerp(b.velocity, frac),
        angles: lerp_angles(a.angles, b.angles, frac),
        turret: Vec3::new(
            lerp_angle_raw(a.turret.x, b.turret.x, frac),
            lerp_angle_raw(a.turret.y, b.turret.y, frac),
            lerp_angle_raw(a.turret.z, b.turret.z, frac),
        ),
        top_mg_pitch_yaw: (
            lerp_angle_raw(a.top_mg.x, b.top_mg.x, frac),
            lerp_angle_raw(a.top_mg.y, b.top_mg.y, frac),
        ),
    }
}

/// `(time, origin, velocity)` sample of `ent` received in a snapshot at `snap_time`, or `None`
/// for trajectories that are not snapshot-driven.
fn sample_of(ent: &EntityState, snap_time: i32) -> Option<(i32, Vec3, Vec3)> {
    let pos = &ent.pos;
    let recent = |t: i32| t <= snap_time && t > snap_time.saturating_sub(MAX_SAMPLE_AGE_MS);
    let time = match pos.tr_type {
        // Native vehicles stamp the server time of the state; players leave `trTime` at 0.
        TrajectoryType::Interpolate if ent.e_type == ET_VEHICLE && recent(pos.tr_time) => {
            pos.tr_time
        }
        TrajectoryType::Interpolate => snap_time,
        TrajectoryType::LinearStop if recent(pos.tr_time) => pos.tr_time,
        _ => return None,
    };
    let finite = pos.tr_base.is_finite()
        && pos.tr_delta.is_finite()
        && ent.apos.tr_base.is_finite()
        && ent.angles.is_finite()
        && ent.angles2.is_finite();
    finite.then_some((time, pos.tr_base, pos.tr_delta))
}

/// Received-state tracks of remote players and vehicles, fed by every accepted snapshot.
#[derive(Debug, Clone, Default)]
pub(super) struct RemoteMotionTracks {
    /// Direct-indexed tracks for client entity slots `0..DIRECT_TRACK_SLOTS` (`0..128`), allocated
    /// lazily once a Native server is detected.
    client_tracks: Vec<Option<MotionTrack>>,
    /// Overflow tracks for entity numbers outside `0..DIRECT_TRACK_SLOTS` (e.g. vehicles).
    overflow_tracks: HashMap<i32, MotionTrack>,
    latest_time: Option<i32>,
    /// Moving average of the gap between accepted snapshots (ms; `0` until measured).
    snap_interval_ms: f32,
    native: bool,
}

impl RemoteMotionTracks {
    #[inline]
    fn direct_slot(number: i32) -> Option<usize> {
        usize::try_from(number)
            .ok()
            .filter(|&i| i < DIRECT_TRACK_SLOTS)
    }

    /// Drop all tracks and forget the Native signature (new server / map).
    pub(super) fn clear(&mut self) {
        self.client_tracks.fill(None);
        self.overflow_tracks.clear();
        self.latest_time = None;
        self.snap_interval_ms = 0.0;
        self.native = false;
    }

    /// Drop all tracks after a server restart (`SNAPFLAG_SERVERCOUNT` flip), keeping the
    /// detected server kind.
    pub(super) fn restart(&mut self) {
        self.client_tracks.fill(None);
        self.overflow_tracks.clear();
        self.latest_time = None;
    }

    /// Whether tracked poses replace snapshot-pair interpolation (Native server detected).
    #[must_use]
    pub(super) const fn enabled(&self) -> bool {
        self.native
    }

    /// Record the distinct states of `snap`'s players and vehicles. `render_ms` is the client's
    /// current render time (before any per-entity extra delay).
    pub(super) fn ingest(&mut self, snap: &Snapshot, render_ms: f64) {
        if !self.native && has_native_signature(snap) {
            self.native = true;
        }
        if self.latest_time.is_some_and(|t| snap.server_time <= t) {
            return;
        }
        if self.snap_interval_ms <= 0.0 {
            self.snap_interval_ms = DEFAULT_INTERVAL_MS;
        }
        if let Some(prev) = self.latest_time {
            let gap = snap.server_time.saturating_sub(prev);
            if (1..=MAX_SNAPSHOT_GAP_MS).contains(&gap) {
                self.snap_interval_ms += (gap as f32 - self.snap_interval_ms) * INTERVAL_EMA_WEIGHT;
            }
        }
        self.latest_time = Some(snap.server_time);
        if !self.native {
            return;
        }
        if self.client_tracks.len() < DIRECT_TRACK_SLOTS {
            self.client_tracks.resize(DIRECT_TRACK_SLOTS, None);
        }
        let snap_time = snap.server_time;
        let snap_interval_ms = self.snap_interval_ms;
        for ent in &snap.entities {
            if ent.e_type != ET_PLAYER && ent.e_type != ET_VEHICLE {
                continue;
            }
            let Some((time, origin, velocity)) = sample_of(ent, snap_time) else {
                if let Some(slot) = Self::direct_slot(ent.number) {
                    self.client_tracks[slot] = None;
                } else {
                    self.overflow_tracks.remove(&ent.number);
                }
                continue;
            };
            let track = if let Some(slot) = Self::direct_slot(ent.number) {
                self.client_tracks[slot].get_or_insert_with(MotionTrack::default)
            } else {
                self.overflow_tracks.entry(ent.number).or_default()
            };
            track.seen_time = snap_time;
            let teleport_bit = ent.e_flags & EF_TELEPORT_BIT;
            if track.is_empty()
                || track.e_type != ent.e_type
                || track.teleport_bit != teleport_bit
            {
                track.reset(ent.e_type, teleport_bit);
            }
            let key = SampleKey::of(ent);
            if !track.is_empty() && track.key == key {
                // Carried forward unchanged (or re-timed): no new information.
                continue;
            }
            track.key = key;
            let eval_ms = render_ms - track.delay_at(render_ms);
            let was_extrapolating = track
                .last_sample()
                .is_some_and(|last| eval_ms > f64::from(last.time));
            let before = was_extrapolating.then(|| track.evaluate(eval_ms)).flatten();
            let outcome = track.push(MotionSample {
                time,
                origin,
                velocity,
                angles: ent.apos.tr_base,
                turret: ent.angles,
                top_mg: ent.angles2,
            });
            if outcome == PushOutcome::Pushed
                && let (Some(before), Some(after)) = (before, track.evaluate_raw(eval_ms))
            {
                let origin_off = before.origin - after.origin;
                let angles_off = Vec3::new(
                    shortest_angle_delta(after.angles.x, before.angles.x),
                    shortest_angle_delta(after.angles.y, before.angles.y),
                    shortest_angle_delta(after.angles.z, before.angles.z),
                );
                let turret_off = Vec3::new(
                    shortest_angle_delta(after.turret.x, before.turret.x),
                    shortest_angle_delta(after.turret.y, before.turret.y),
                    shortest_angle_delta(after.turret.z, before.turret.z),
                );
                let top_mg_off = (
                    shortest_angle_delta(after.top_mg_pitch_yaw.0, before.top_mg_pitch_yaw.0),
                    shortest_angle_delta(after.top_mg_pitch_yaw.1, before.top_mg_pitch_yaw.1),
                );
                let finite = origin_off.is_finite()
                    && angles_off.is_finite()
                    && turret_off.is_finite()
                    && top_mg_off.0.is_finite()
                    && top_mg_off.1.is_finite();
                let non_trivial = origin_off.length_squared() >= 1e-6
                    || angles_off.length_squared() >= 1e-6
                    || turret_off.length_squared() >= 1e-6
                    || top_mg_off.0.abs() >= 1e-3
                    || top_mg_off.1.abs() >= 1e-3;
                track.correction = (finite && non_trivial).then_some(CorrectionOffset {
                    start_ms: eval_ms,
                    origin: origin_off,
                    angles: angles_off,
                    turret: turret_off,
                    top_mg: top_mg_off,
                });
            }
            track.retarget_delay(render_ms, snap_interval_ms);
        }
        for slot in &mut self.client_tracks {
            if slot.as_ref().is_some_and(|t| t.seen_time != snap_time) {
                *slot = None;
            }
        }
        self.overflow_tracks.retain(|_, t| t.seen_time == snap_time);
    }

    /// Pose of entity `number` at client render time `render_ms` (its extra delay applied), or
    /// `None` when it is not tracked (yet) or tracking is disabled.
    #[must_use]
    pub(super) fn pose(&self, number: i32, render_ms: f64) -> Option<RemotePose> {
        if !self.native {
            return None;
        }
        let track = if let Some(slot) = Self::direct_slot(number) {
            self.client_tracks.get(slot)?.as_ref()?
        } else {
            self.overflow_tracks.get(&number)?
        };
        track.evaluate(render_ms - track.delay_at(render_ms))
    }
}
