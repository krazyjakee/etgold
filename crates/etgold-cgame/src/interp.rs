//! Pure-Rust id Tech 3 / W:ET entity trajectory evaluation (`BG_EvaluateTrajectory` /
//! `BG_EvaluateTrajectoryDelta`) and snapshot interpolation (`SnapshotInterpolator`) for Issue #18.
//!
//! All coordinates and angles remain in native id Tech 3 **Z-up `f32`** Quake units and degrees.

use std::collections::{BTreeMap, VecDeque};
use std::f32::consts::TAU;

use etgold_net::{EntityState, Snapshot, Trajectory, TrajectoryType};
use etgold_physics::{CONTENTS_BODY, DynamicEntityCollider, angle_vectors};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Default id Tech 3 / W:ET ballistic gravity acceleration (`DEFAULT_GRAVITY`).
pub const DEFAULT_GRAVITY: f32 = 800.0;

/// Sentinel `entityState_t.solid` value indicating an inline BSP brush submodel (`SOLID_BMODEL`).
pub const SOLID_BMODEL: i32 = 0x00ff_ffff;

/// Entity flag bit flipped when an entity teleports so interpolation snaps instead of lerping.
pub const EF_TELEPORT_BIT: i32 = 0x0000_0004;

/// Maximum buffered snapshots retained by [`SnapshotInterpolator`].
pub const MAX_BUFFERED_SNAPSHOTS: usize = 32;

/// `entityType_t::ET_MOVER`.
pub const ET_MOVER: i32 = 4;

/// Entity flag linking trains together (`EF_PATH_LINK`).
pub const EF_PATH_LINK: i32 = 0x0002_0000;

/// Highest regular entity number (`ENTITYNUM_MAX_NORMAL = MAX_GENTITIES - 2`).
pub const ENTITYNUM_MAX_NORMAL: i32 = 1022;

/// Carry a point riding `mover` from `from_time` to `to_time` (`CG_AdjustPositionForMover`).
///
/// Returns the adjusted point and the mover's angular delta (degrees). `pivot` is the point the
/// reference rotates around (`cg.snap->ps.origin`); the mover's own reference origin is its
/// trajectory evaluated at `to_time`. Path-linked trains (`EF_PATH_LINK`) are evaluated from
/// their trajectories as well.
#[must_use]
pub fn adjust_position_for_mover(
    input: Vec3,
    mover: &EntityState,
    from_time: i32,
    to_time: i32,
    pivot: Vec3,
) -> (Vec3, Vec3) {
    let old_origin = bg_evaluate_trajectory(&mover.pos, from_time);
    let old_angles = bg_evaluate_trajectory(&mover.apos, from_time);
    let origin = bg_evaluate_trajectory(&mover.pos, to_time);
    let angles = bg_evaluate_trajectory(&mover.apos, to_time);

    let mut delta_origin = origin - old_origin;
    let delta_angles = angles - old_angles;

    // `CreateRotationMatrix` + `TransposeMatrix` + `RotatePoint` around the pivot.
    if delta_angles != Vec3::ZERO {
        let (forward, right, up) = angle_vectors(delta_angles);
        let left = -right;
        let org = pivot - origin;
        let rotated = forward * org.x + left * org.y + up * org.z;
        delta_origin += rotated - org;
    }

    (input + delta_origin, delta_angles)
}

/// [`adjust_position_for_mover`] looking `mover_num` up in `entities`; non-movers and
/// out-of-range numbers leave `input` unchanged (`CG_AdjustPositionForMover` guards).
#[must_use]
pub fn adjust_position_for_mover_num(
    input: Vec3,
    mover_num: i32,
    entities: &[EntityState],
    from_time: i32,
    to_time: i32,
    pivot: Vec3,
) -> (Vec3, Vec3) {
    if mover_num <= 0 || mover_num >= ENTITYNUM_MAX_NORMAL {
        return (input, Vec3::ZERO);
    }
    match entities
        .iter()
        .find(|e| e.number == mover_num && e.e_type == ET_MOVER)
    {
        Some(mover) => adjust_position_for_mover(input, mover, from_time, to_time, pivot),
        None => (input, Vec3::ZERO),
    }
}

/// Wrap an angle in degrees into `[0.0, 360.0)`.
#[inline]
#[must_use]
pub fn normalize_angle_360(angle: f32) -> f32 {
    angle.rem_euclid(360.0)
}

/// Shortest signed angular delta from `from` to `to` in degrees, normalized to `(-180.0, 180.0]`.
#[inline]
#[must_use]
pub fn shortest_angle_delta(from: f32, to: f32) -> f32 {
    let mut delta = (to - from) % 360.0;
    if delta > 180.0 {
        delta -= 360.0;
    } else if delta <= -180.0 {
        delta += 360.0;
    }
    delta
}

/// Linearly interpolate between two angles in degrees along the shortest circular arc (`LerpAngle`).
#[inline]
#[must_use]
pub fn lerp_angle(from: f32, to: f32, frac: f32) -> f32 {
    normalize_angle_360(from + shortest_angle_delta(from, to) * frac)
}

/// Component-wise wrap-around angle interpolation for `[pitch, yaw, roll]` vectors in degrees.
#[inline]
#[must_use]
pub fn lerp_angles(from: Vec3, to: Vec3, frac: f32) -> Vec3 {
    Vec3::new(
        lerp_angle(from.x, to.x, frac),
        lerp_angle(from.y, to.y, frac),
        lerp_angle(from.z, to.z, frac),
    )
}

/// Exact id Tech 3 / W:ET `BG_EvaluateTrajectory` using [`DEFAULT_GRAVITY`] (`800.0`).
#[must_use]
pub fn bg_evaluate_trajectory(tr: &Trajectory, at_time_ms: i32) -> Vec3 {
    bg_evaluate_trajectory_with_gravity(tr, at_time_ms, DEFAULT_GRAVITY)
}

/// Exact id Tech 3 / W:ET `BG_EvaluateTrajectory` with an explicit `gravity` constant.
///
/// Supports `TR_STATIONARY`, `TR_INTERPOLATE`, `TR_LINEAR`, `TR_LINEAR_STOP`,
/// `TR_LINEAR_STOP_BACK`, `TR_SINE`, `TR_GRAVITY`, `TR_GRAVITY_LOW`, `TR_GRAVITY_FLOAT`,
/// `TR_GRAVITY_PAUSED`, `TR_ACCELERATE`, `TR_DECCELERATE`, `TR_SPLINE`, and `TR_LINEAR_PATH`.
#[must_use]
pub fn bg_evaluate_trajectory_with_gravity(tr: &Trajectory, at_time_ms: i32, gravity: f32) -> Vec3 {
    match tr.tr_type {
        TrajectoryType::Stationary
        | TrajectoryType::Interpolate
        | TrajectoryType::GravityPaused => tr.tr_base,
        TrajectoryType::Linear => {
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::LinearStop => {
            let mut clamped_time = at_time_ms;
            if tr.tr_duration > 0 && clamped_time > tr.tr_time + tr.tr_duration {
                clamped_time = tr.tr_time + tr.tr_duration;
            }
            let mut delta_time = (clamped_time - tr.tr_time) as f32 * 0.001;
            if delta_time < 0.0 {
                delta_time = 0.0;
            }
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::LinearStopBack => {
            let mut clamped_time = at_time_ms;
            if tr.tr_duration > 0 && clamped_time > tr.tr_time + tr.tr_duration {
                clamped_time = tr.tr_time + tr.tr_duration;
            }
            let mut delta_time = (tr.tr_time + tr.tr_duration - clamped_time) as f32 * 0.001;
            if delta_time < 0.0 {
                delta_time = 0.0;
            }
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::Sine => {
            if tr.tr_duration <= 0 {
                return tr.tr_base;
            }
            let delta_time = (at_time_ms - tr.tr_time) as f32 / tr.tr_duration as f32;
            let phase = (delta_time * TAU).sin();
            tr.tr_base + tr.tr_delta * phase
        }
        TrajectoryType::Gravity => {
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            result.z -= 0.5 * gravity * delta_time * delta_time;
            result
        }
        TrajectoryType::GravityLow => {
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            // Exact W:ET `TR_GRAVITY_LOW` uses 30% of default gravity.
            result.z -= 0.5 * (gravity * 0.3) * delta_time * delta_time;
            result
        }
        TrajectoryType::GravityFloat => {
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            // Exact W:ET `TR_GRAVITY_FLOAT` uses 10% of default gravity.
            result.z -= 0.5 * (gravity * 0.1) * delta_time * delta_time;
            result
        }
        TrajectoryType::Accelerate => {
            let mut delta_time = ((at_time_ms - tr.tr_time) as f32 * 0.001).max(0.0);
            if tr.tr_duration > 0 {
                let max_dt = tr.tr_duration as f32 * 0.001;
                delta_time = delta_time.min(max_dt);
            }
            // Constant acceleration from rest: p(t) = p0 + 0.5 * a * t^2
            // (matches W:ET `TR_ACCELERATE` where trDelta encodes acceleration / target velocity).
            let accel = if tr.tr_duration > 0 {
                tr.tr_delta / (tr.tr_duration as f32 * 0.001)
            } else {
                tr.tr_delta
            };
            tr.tr_base + accel * (0.5 * delta_time * delta_time)
        }
        TrajectoryType::Decelerate => {
            let mut delta_time = ((at_time_ms - tr.tr_time) as f32 * 0.001).max(0.0);
            if tr.tr_duration > 0 {
                let duration_s = tr.tr_duration as f32 * 0.001;
                delta_time = delta_time.min(duration_s);
                // Smoothly decelerate from initial velocity `tr_delta` to 0 over `tr_duration`:
                // v(t) = v0 * (1 - t / T), p(t) = p0 + v0 * t - 0.5 * (v0 / T) * t^2.
                tr.tr_base + tr.tr_delta * (delta_time - 0.5 * delta_time * delta_time / duration_s)
            } else {
                tr.tr_base + tr.tr_delta * delta_time
            }
        }
        TrajectoryType::Spline | TrajectoryType::LinearPath => {
            if tr.tr_duration <= 0 {
                return tr.tr_base;
            }
            let frac = ((at_time_ms - tr.tr_time) as f32 / tr.tr_duration as f32).clamp(0.0, 1.0);
            tr.tr_base + tr.tr_delta * frac
        }
    }
}

/// Exact id Tech 3 / W:ET `BG_EvaluateTrajectoryDelta` (instantaneous velocity in units/sec)
/// using [`DEFAULT_GRAVITY`] (`800.0`).
#[must_use]
pub fn bg_evaluate_trajectory_delta(tr: &Trajectory, at_time_ms: i32) -> Vec3 {
    bg_evaluate_trajectory_delta_with_gravity(tr, at_time_ms, DEFAULT_GRAVITY)
}

/// Exact id Tech 3 / W:ET `BG_EvaluateTrajectoryDelta` with an explicit `gravity` constant.
#[must_use]
pub fn bg_evaluate_trajectory_delta_with_gravity(
    tr: &Trajectory,
    at_time_ms: i32,
    gravity: f32,
) -> Vec3 {
    match tr.tr_type {
        TrajectoryType::Stationary
        | TrajectoryType::Interpolate
        | TrajectoryType::GravityPaused => Vec3::ZERO,
        TrajectoryType::Linear => tr.tr_delta,
        TrajectoryType::LinearStop => {
            if at_time_ms < tr.tr_time
                || (tr.tr_duration > 0 && at_time_ms >= tr.tr_time + tr.tr_duration)
            {
                Vec3::ZERO
            } else {
                tr.tr_delta
            }
        }
        TrajectoryType::LinearStopBack => {
            if at_time_ms < tr.tr_time
                || (tr.tr_duration > 0 && at_time_ms >= tr.tr_time + tr.tr_duration)
            {
                Vec3::ZERO
            } else {
                -tr.tr_delta
            }
        }
        TrajectoryType::Sine => {
            if tr.tr_duration <= 0 {
                return Vec3::ZERO;
            }
            let duration_s = tr.tr_duration as f32 * 0.001;
            let delta_time = (at_time_ms - tr.tr_time) as f32 / tr.tr_duration as f32;
            let phase = (delta_time * TAU).cos() * (TAU / duration_s);
            tr.tr_delta * phase
        }
        TrajectoryType::Gravity => {
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= gravity * delta_time;
            vel
        }
        TrajectoryType::GravityLow => {
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= (gravity * 0.3) * delta_time;
            vel
        }
        TrajectoryType::GravityFloat => {
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= (gravity * 0.1) * delta_time;
            vel
        }
        TrajectoryType::Accelerate => {
            if at_time_ms < tr.tr_time {
                return Vec3::ZERO;
            }
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            if tr.tr_duration > 0 {
                let duration_s = tr.tr_duration as f32 * 0.001;
                if delta_time >= duration_s {
                    return Vec3::ZERO;
                }
                tr.tr_delta * (delta_time / duration_s)
            } else {
                tr.tr_delta * delta_time
            }
        }
        TrajectoryType::Decelerate => {
            if at_time_ms < tr.tr_time {
                return Vec3::ZERO;
            }
            let delta_time = (at_time_ms - tr.tr_time) as f32 * 0.001;
            if tr.tr_duration > 0 {
                let duration_s = tr.tr_duration as f32 * 0.001;
                if delta_time >= duration_s {
                    return Vec3::ZERO;
                }
                tr.tr_delta * (1.0 - delta_time / duration_s)
            } else {
                tr.tr_delta
            }
        }
        TrajectoryType::Spline | TrajectoryType::LinearPath => {
            if tr.tr_duration <= 0
                || at_time_ms < tr.tr_time
                || at_time_ms >= tr.tr_time + tr.tr_duration
            {
                Vec3::ZERO
            } else {
                tr.tr_delta / (tr.tr_duration as f32 * 0.001)
            }
        }
    }
}

/// Decode a packed id Tech 3 `entityState_t.solid` integer into `(mins, maxs)` AABB bounds.
///
/// Returns `None` when `solid == 0` (non-solid) or `solid == SOLID_BMODEL` (`0xffffff`, inline BSP
/// brush submodel).
#[must_use]
pub fn decode_packed_solid_bounds(solid: i32) -> Option<(Vec3, Vec3)> {
    if solid <= 0 || solid == SOLID_BMODEL {
        return None;
    }
    let x = (solid & 255) as f32;
    let zd = ((solid >> 8) & 255) as f32;
    let zu = (((solid >> 16) & 255) - 32) as f32;
    Some((Vec3::new(-x, -x, -zd), Vec3::new(x, x, zu)))
}

/// Encode `(mins, maxs)` into a packed id Tech 3 `entityState_t.solid` integer (for tests & tools).
#[must_use]
pub fn encode_packed_solid_bounds(mins: Vec3, maxs: Vec3) -> i32 {
    let x = (maxs.x.round() as i32).clamp(1, 255);
    let zd = ((-mins.z).round() as i32).clamp(1, 255);
    let zu = ((maxs.z.round() as i32) + 32).clamp(1, 255);
    x | (zd << 8) | (zu << 16)
}

/// Evaluated world-space pose of a networked entity at the current `cg_time`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterpolatedEntity {
    /// Networked entity slot (`0..1023`).
    pub number: i32,
    /// Entity type (`entityType_t`).
    pub e_type: i32,
    /// Entity flags (`EF_*`).
    pub e_flags: i32,
    /// Interpolated or trajectory-evaluated world origin (Z-up).
    pub origin: Vec3,
    /// Interpolated or trajectory-evaluated Euler angles `[pitch, yaw, roll]` in degrees.
    pub angles: Vec3,
    /// Estimated instantaneous velocity (units/sec, Z-up).
    pub velocity: Vec3,
    /// Inline BSP submodel index (`*1`, `*2`, ...) when `solid == SOLID_BMODEL && modelindex > 0`.
    pub inline_model_index: Option<usize>,
    /// Primary `CS_MODELS` model index.
    pub model_index: i32,
    /// Active weapon index.
    pub weapon: i32,
    /// Client slot index (for player entities).
    pub client_num: i32,
    /// Team or class tag.
    pub team_num: i32,
    /// `true` if `EF_TELEPORT_BIT` flipped between `snap` and `next_snap`.
    pub teleported: bool,
    /// Underlying current-snapshot [`EntityState`].
    pub state: EntityState,
}

/// Manages the active `(snap, next_snap)` interpolation window, computes `cg_time` and
/// `frame_interpolation` (`0.0..=1.0`), and evaluates all entity & inline brush mover poses.
#[derive(Debug, Clone)]
pub struct SnapshotInterpolator {
    snap: Option<Snapshot>,
    next_snap: Option<Snapshot>,
    queue: VecDeque<Snapshot>,
    cg_time: i32,
    frame_interpolation: f32,
    gravity: f32,
}

impl Default for SnapshotInterpolator {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotInterpolator {
    /// Create a new [`SnapshotInterpolator`] with default gravity (`800.0`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            snap: None,
            next_snap: None,
            queue: VecDeque::with_capacity(MAX_BUFFERED_SNAPSHOTS),
            cg_time: 0,
            frame_interpolation: 0.0,
            gravity: DEFAULT_GRAVITY,
        }
    }

    /// Clear all buffered snapshots and reset interpolation timers.
    pub fn reset(&mut self) {
        self.snap = None;
        self.next_snap = None;
        self.queue.clear();
        self.cg_time = 0;
        self.frame_interpolation = 0.0;
    }

    /// Override gravity used for ballistic trajectories (default `800.0`).
    pub fn set_gravity(&mut self, gravity: f32) {
        self.gravity = gravity;
    }

    /// Current client interpolation timestamp (`cg.time`, server milliseconds).
    #[must_use]
    pub const fn cg_time(&self) -> i32 {
        self.cg_time
    }

    /// Current snapshot blend factor in `0.0..=1.0` (`cg.frameInterpolation`).
    #[must_use]
    pub const fn frame_interpolation(&self) -> f32 {
        self.frame_interpolation
    }

    /// Borrow the active base snapshot (`cg.snap`).
    #[must_use]
    pub fn snap(&self) -> Option<&Snapshot> {
        self.snap.as_ref()
    }

    /// Borrow the active target snapshot (`cg.nextSnap`), if buffered.
    #[must_use]
    pub fn next_snap(&self) -> Option<&Snapshot> {
        self.next_snap.as_ref()
    }

    /// Push a newly decoded server [`Snapshot`] into the interpolation buffer.
    ///
    /// Invalid snapshots or snapshots older than the newest queued `server_time` are ignored.
    pub fn push_snapshot(&mut self, snap: Snapshot) {
        if !snap.valid {
            return;
        }

        if self.snap.is_none() {
            self.cg_time = snap.server_time;
            self.snap = Some(snap);
            self.frame_interpolation = 0.0;
            return;
        }

        if self.next_snap.is_none() {
            let cur_time = self.snap.as_ref().map_or(i32::MIN, |s| s.server_time);
            if snap.server_time > cur_time {
                self.next_snap = Some(snap);
            } else if snap.server_time == cur_time {
                self.snap = Some(snap);
            }
            return;
        }

        let latest_time = self
            .queue
            .back()
            .or(self.next_snap.as_ref())
            .map_or(i32::MIN, |s| s.server_time);

        if snap.server_time <= latest_time {
            return;
        }

        if self.queue.len() >= MAX_BUFFERED_SNAPSHOTS {
            self.queue.pop_front();
        }
        self.queue.push_back(snap);
    }

    /// Advance `cg_time` to `target_cg_time`, rolling `(snap, next_snap)` forward through queued
    /// snapshots and recomputing [`Self::frame_interpolation`] in `0.0..=1.0`.
    pub fn advance_time(&mut self, target_cg_time: i32) {
        self.cg_time = target_cg_time;

        // Roll forward while `cg_time` has passed `next_snap.server_time`.
        while let Some(next_time) = self.next_snap.as_ref().map(|s| s.server_time) {
            if self.cg_time >= next_time {
                if let Some(promoted) = self.next_snap.take() {
                    self.snap = Some(promoted);
                }
                self.next_snap = self.queue.pop_front();
            } else {
                break;
            }
        }

        match (&self.snap, &self.next_snap) {
            (Some(s0), Some(s1)) => {
                let span = s1.server_time - s0.server_time;
                if span > 0 {
                    let frac = (self.cg_time - s0.server_time) as f32 / span as f32;
                    self.frame_interpolation = frac.clamp(0.0, 1.0);
                } else {
                    self.frame_interpolation = 0.0;
                }
            }
            _ => {
                self.frame_interpolation = 0.0;
            }
        }
    }

    /// Interpolate all entities from `(snap, next_snap)` at the current `cg_time` and
    /// `frame_interpolation`.
    ///
    /// Handles both `TR_INTERPOLATE` snapshot blending (with shortest-arc angle wrap-around and
    /// `EF_TELEPORT_BIT` snap suppression) and parametric `BG_EvaluateTrajectory` motion (including
    /// inline brush movers `*1`, `*2` such as doors, elevators, tanks, and bridges).
    #[must_use]
    pub fn interpolate_entities(&self) -> Vec<InterpolatedEntity> {
        let Some(snap) = &self.snap else {
            return Vec::new();
        };

        let next_map: BTreeMap<i32, &EntityState> = self
            .next_snap
            .as_ref()
            .map(|ns| ns.entities.iter().map(|e| (e.number, e)).collect())
            .unwrap_or_default();

        let snap_dt_sec = self
            .next_snap
            .as_ref()
            .map(|ns| ((ns.server_time - snap.server_time) as f32 * 0.001).max(0.001))
            .unwrap_or(0.05);

        let frac = self.frame_interpolation;
        let cg_time = self.cg_time;
        let mut out = Vec::with_capacity(snap.entities.len());

        for ent in &snap.entities {
            let next_ent = next_map.get(&ent.number).copied();
            let teleported =
                next_ent.is_some_and(|n| ((ent.e_flags ^ n.e_flags) & EF_TELEPORT_BIT) != 0);

            let can_lerp = !teleported && next_ent.is_some();

            let (origin, velocity) = if can_lerp && ent.pos.tr_type == TrajectoryType::Interpolate {
                let next = next_ent.expect("checked is_some above");
                let a = ent.pos.tr_base;
                let b = next.pos.tr_base;
                (a.lerp(b, frac), (b - a) / snap_dt_sec)
            } else {
                let mut origin =
                    bg_evaluate_trajectory_with_gravity(&ent.pos, cg_time, self.gravity);
                // Adjust for riding a mover if it wasn't rolled into the predicted player state.
                if ent.number != snap.player_state.client_num {
                    origin = adjust_position_for_mover_num(
                        origin,
                        ent.ground_entity_num,
                        &snap.entities,
                        snap.server_time,
                        cg_time,
                        snap.player_state.origin,
                    )
                    .0;
                }
                (
                    origin,
                    bg_evaluate_trajectory_delta_with_gravity(&ent.pos, cg_time, self.gravity),
                )
            };

            let angles = if can_lerp && ent.apos.tr_type == TrajectoryType::Interpolate {
                let next = next_ent.expect("checked is_some above");
                lerp_angles(ent.apos.tr_base, next.apos.tr_base, frac)
            } else {
                let raw = bg_evaluate_trajectory_with_gravity(&ent.apos, cg_time, self.gravity);
                Vec3::new(
                    normalize_angle_360(raw.x),
                    normalize_angle_360(raw.y),
                    normalize_angle_360(raw.z),
                )
            };

            let inline_model_index = if ent.solid == SOLID_BMODEL && ent.modelindex > 0 {
                Some(ent.modelindex as usize)
            } else {
                None
            };

            out.push(InterpolatedEntity {
                number: ent.number,
                e_type: ent.e_type,
                e_flags: ent.e_flags,
                origin,
                angles,
                velocity,
                inline_model_index,
                model_index: ent.modelindex,
                weapon: ent.weapon,
                client_num: ent.client_num,
                team_num: ent.team_num,
                teleported,
                state: ent.clone(),
            });
        }

        out
    }

    /// Build [`DynamicEntityCollider`] descriptors from the current interpolated entities for use
    /// with `etgold_physics::CompositeWorld` during client-side prediction.
    ///
    /// Skips the local player's own entity (`local_client_num`).
    #[must_use]
    pub fn build_dynamic_colliders(
        &self,
        interpolated: &[InterpolatedEntity],
        local_client_num: i32,
    ) -> Vec<DynamicEntityCollider> {
        let mut colliders = Vec::new();
        for ent in interpolated {
            if ent.number == local_client_num {
                continue;
            }
            if let Some(model_idx) = ent.inline_model_index {
                colliders.push(DynamicEntityCollider::InlineModel {
                    entity_num: ent.number,
                    model_idx,
                    origin: ent.origin,
                    angles_deg: ent.angles,
                });
            } else if let Some((mins, maxs)) = decode_packed_solid_bounds(ent.state.solid) {
                colliders.push(DynamicEntityCollider::TempBox {
                    entity_num: ent.number,
                    origin: ent.origin,
                    mins,
                    maxs,
                    contents: CONTENTS_BODY,
                });
            }
        }
        colliders
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;

    fn make_tr(
        tr_type: TrajectoryType,
        tr_time: i32,
        tr_duration: i32,
        tr_base: Vec3,
        tr_delta: Vec3,
    ) -> Trajectory {
        Trajectory {
            tr_type,
            tr_type_raw: tr_type.as_i32(),
            tr_time,
            tr_duration,
            tr_base,
            tr_delta,
        }
    }

    #[test]
    fn evaluate_all_required_trajectory_types_and_deltas() {
        // TR_STATIONARY & TR_INTERPOLATE
        let st = make_tr(
            TrajectoryType::Stationary,
            1000,
            0,
            Vec3::new(10.0, 20.0, 30.0),
            Vec3::new(100.0, 0.0, 0.0),
        );
        assert_eq!(
            bg_evaluate_trajectory(&st, 2500),
            Vec3::new(10.0, 20.0, 30.0)
        );
        assert_eq!(bg_evaluate_trajectory_delta(&st, 2500), Vec3::ZERO);

        let interp = make_tr(
            TrajectoryType::Interpolate,
            1000,
            0,
            Vec3::new(5.0, 6.0, 7.0),
            Vec3::X,
        );
        assert_eq!(
            bg_evaluate_trajectory(&interp, 2500),
            Vec3::new(5.0, 6.0, 7.0)
        );
        assert_eq!(bg_evaluate_trajectory_delta(&interp, 2500), Vec3::ZERO);

        // TR_LINEAR
        let lin = make_tr(
            TrajectoryType::Linear,
            1000,
            0,
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(200.0, -100.0, 50.0),
        );
        assert!(
            (bg_evaluate_trajectory(&lin, 1500) - Vec3::new(100.0, -50.0, 25.0)).length() < 1e-4
        );
        assert_eq!(
            bg_evaluate_trajectory_delta(&lin, 1500),
            Vec3::new(200.0, -100.0, 50.0)
        );

        // TR_LINEAR_STOP (clamps at tr_time + tr_duration)
        let stop = make_tr(
            TrajectoryType::LinearStop,
            1000,
            500,
            Vec3::ZERO,
            Vec3::new(100.0, 0.0, 0.0),
        );
        assert!((bg_evaluate_trajectory(&stop, 1250).x - 25.0).abs() < 1e-4);
        assert!((bg_evaluate_trajectory(&stop, 3000).x - 50.0).abs() < 1e-4);
        assert_eq!(bg_evaluate_trajectory_delta(&stop, 3000), Vec3::ZERO);
        assert_eq!(
            bg_evaluate_trajectory_delta(&stop, 1250),
            Vec3::new(100.0, 0.0, 0.0)
        );

        // TR_SINE (quarter period -> sin(pi/2) = 1.0, cos(pi/2) = 0.0)
        let sine = make_tr(
            TrajectoryType::Sine,
            1000,
            2000,
            Vec3::new(0.0, 0.0, 10.0),
            Vec3::new(0.0, 0.0, 32.0),
        );
        let sine_pos = bg_evaluate_trajectory(&sine, 1500);
        assert!((sine_pos.z - (10.0 + 32.0 * FRAC_PI_2.sin())).abs() < 1e-4);
        let sine_vel = bg_evaluate_trajectory_delta(&sine, 1500);
        assert!(sine_vel.z.abs() < 1e-3);

        // TR_GRAVITY (t = 1.0s => z = z0 + vz*1 - 0.5*800*1 = z0 + vz - 400)
        let grav = make_tr(
            TrajectoryType::Gravity,
            1000,
            0,
            Vec3::new(0.0, 0.0, 500.0),
            Vec3::new(100.0, 0.0, 200.0),
        );
        let gpos = bg_evaluate_trajectory(&grav, 2000);
        assert!((gpos - Vec3::new(100.0, 0.0, 300.0)).length() < 1e-4);
        let gvel = bg_evaluate_trajectory_delta(&grav, 2000);
        assert!((gvel - Vec3::new(100.0, 0.0, -600.0)).length() < 1e-4);

        // TR_GRAVITY_LOW (30% of 800 = 240 => -0.5 * 240 * 1 = -120)
        let grav_low = make_tr(
            TrajectoryType::GravityLow,
            1000,
            0,
            Vec3::new(0.0, 0.0, 500.0),
            Vec3::ZERO,
        );
        assert!((bg_evaluate_trajectory(&grav_low, 2000).z - 380.0).abs() < 1e-4);
        assert!((bg_evaluate_trajectory_delta(&grav_low, 2000).z - (-240.0)).abs() < 1e-4);

        // TR_GRAVITY_PAUSED
        let paused = make_tr(
            TrajectoryType::GravityPaused,
            1000,
            0,
            Vec3::new(1.0, 2.0, 3.0),
            Vec3::new(50.0, 0.0, 100.0),
        );
        assert_eq!(
            bg_evaluate_trajectory(&paused, 3000),
            Vec3::new(1.0, 2.0, 3.0)
        );
        assert_eq!(bg_evaluate_trajectory_delta(&paused, 3000), Vec3::ZERO);

        // TR_ACCELERATE (duration 2.0s, target vel 200 -> a = 100 -> at t = 1s, p = 50, v = 100)
        let acc = make_tr(
            TrajectoryType::Accelerate,
            1000,
            2000,
            Vec3::ZERO,
            Vec3::new(200.0, 0.0, 0.0),
        );
        assert!((bg_evaluate_trajectory(&acc, 2000).x - 50.0).abs() < 1e-4);
        assert!((bg_evaluate_trajectory_delta(&acc, 2000).x - 100.0).abs() < 1e-4);

        // TR_DECCELERATE (duration 2.0s, initial vel 200 -> at t = 1s, p = 150, v = 100; at t = 2s, p = 200, v = 0)
        let dec = make_tr(
            TrajectoryType::Decelerate,
            1000,
            2000,
            Vec3::ZERO,
            Vec3::new(200.0, 0.0, 0.0),
        );
        assert!((bg_evaluate_trajectory(&dec, 2000).x - 150.0).abs() < 1e-4);
        assert!((bg_evaluate_trajectory_delta(&dec, 2000).x - 100.0).abs() < 1e-4);
        assert!((bg_evaluate_trajectory(&dec, 3000).x - 200.0).abs() < 1e-4);
        assert_eq!(bg_evaluate_trajectory_delta(&dec, 3000), Vec3::ZERO);
    }

    #[test]
    fn snapshot_interpolator_wraps_angles_and_handles_inline_brush_movers() {
        let mut interp = SnapshotInterpolator::new();

        // Entity 1: player with TR_INTERPOLATE crossing yaw 350 -> 10 (shortest arc through 0).
        let mut e1_a = EntityState {
            number: 1,
            solid: encode_packed_solid_bounds(
                Vec3::new(-18.0, -18.0, -24.0),
                Vec3::new(18.0, 18.0, 48.0),
            ),
            ..EntityState::default()
        };
        e1_a.pos = make_tr(
            TrajectoryType::Interpolate,
            1000,
            0,
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::ZERO,
        );
        e1_a.apos = make_tr(
            TrajectoryType::Interpolate,
            1000,
            0,
            Vec3::new(0.0, 350.0, 0.0),
            Vec3::ZERO,
        );

        let mut e1_b = e1_a.clone();
        e1_b.pos.tr_base = Vec3::new(100.0, 0.0, 0.0);
        e1_b.apos.tr_base = Vec3::new(0.0, 10.0, 0.0);

        // Entity 20: inline brush mover (*2 sliding door) using TR_LINEAR_STOP.
        let mut door_a = EntityState {
            number: 20,
            solid: SOLID_BMODEL,
            modelindex: 2,
            ..EntityState::default()
        };
        door_a.pos = make_tr(
            TrajectoryType::LinearStop,
            1000,
            1000,
            Vec3::new(100.0, 50.0, 0.0),
            Vec3::new(0.0, 0.0, 64.0),
        );
        let door_b = door_a.clone();

        interp.push_snapshot(Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            entities: vec![e1_a, door_a],
            ..Snapshot::default()
        });
        interp.push_snapshot(Snapshot {
            server_time: 1100,
            message_num: 2,
            valid: true,
            entities: vec![e1_b, door_b],
            ..Snapshot::default()
        });

        interp.advance_time(1050);
        assert!((interp.frame_interpolation() - 0.5).abs() < 1e-6);

        let ents = interp.interpolate_entities();
        assert_eq!(ents.len(), 2);

        // Player lerped halfway to x=50 and yaw wrapped cleanly to 0° (not 180°!).
        assert!((ents[0].origin.x - 50.0).abs() < 1e-4);
        assert!(
            shortest_angle_delta(ents[0].angles.y, 0.0).abs() < 1e-4,
            "expected yaw 0°, got {}",
            ents[0].angles.y
        );

        // Inline brush door *2 evaluated at t=1050ms -> z = 0.05 * 64 = 3.2.
        assert_eq!(ents[1].inline_model_index, Some(2));
        assert!((ents[1].origin.z - 3.2).abs() < 1e-4);

        // Dynamic colliders include TempBox for player 1 and InlineModel for door 20.
        let colliders = interp.build_dynamic_colliders(&ents, 0);
        assert_eq!(colliders.len(), 2);
        assert!(matches!(
            colliders[0],
            DynamicEntityCollider::TempBox { entity_num: 1, .. }
        ));
        assert!(matches!(
            colliders[1],
            DynamicEntityCollider::InlineModel {
                entity_num: 20,
                model_idx: 2,
                ..
            }
        ));
    }

    #[test]
    fn adjust_position_for_mover_translates_and_rotates_riders() {
        // Lift rising 100 u/s: a rider moves with it between the two times.
        let lift = EntityState {
            number: 50,
            e_type: ET_MOVER,
            pos: make_tr(
                TrajectoryType::Linear,
                1000,
                0,
                Vec3::ZERO,
                Vec3::new(0.0, 0.0, 100.0),
            ),
            ..EntityState::default()
        };
        let (out, delta) =
            adjust_position_for_mover(Vec3::new(5.0, 6.0, 40.0), &lift, 1000, 1100, Vec3::ZERO);
        assert!((out - Vec3::new(5.0, 6.0, 50.0)).length() < 1e-4);
        assert_eq!(delta, Vec3::ZERO);

        // Turntable yawing 90 deg/s around the origin carries a rider at +X to +Y.
        let turntable = EntityState {
            number: 51,
            e_type: ET_MOVER,
            apos: make_tr(
                TrajectoryType::Linear,
                0,
                0,
                Vec3::ZERO,
                Vec3::new(0.0, 90.0, 0.0),
            ),
            ..EntityState::default()
        };
        let rider = Vec3::new(100.0, 0.0, 0.0);
        let (out, delta) = adjust_position_for_mover(rider, &turntable, 0, 1000, rider);
        assert!((delta.y - 90.0).abs() < 1e-4);
        assert!((out - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3, "{out:?}");

        // Non-movers, the world and out-of-range numbers are left alone.
        let ents = [lift.clone()];
        let p = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(adjust_position_for_mover_num(p, 0, &ents, 1000, 1100, p).0, p);
        assert_eq!(adjust_position_for_mover_num(p, 7, &ents, 1000, 1100, p).0, p);
        assert_eq!(
            adjust_position_for_mover_num(p, ENTITYNUM_MAX_NORMAL, &ents, 1000, 1100, p).0,
            p
        );
    }

    #[test]
    fn interpolated_entities_ride_movers_between_snapshot_and_cg_time() {
        let mut interp = SnapshotInterpolator::new();
        let lift = EntityState {
            number: 50,
            e_type: ET_MOVER,
            solid: SOLID_BMODEL,
            modelindex: 1,
            pos: make_tr(
                TrajectoryType::Linear,
                1000,
                0,
                Vec3::ZERO,
                Vec3::new(0.0, 0.0, 100.0),
            ),
            ..EntityState::default()
        };
        let rider = EntityState {
            number: 5,
            ground_entity_num: 50,
            pos: make_tr(
                TrajectoryType::Stationary,
                1000,
                0,
                Vec3::new(0.0, 0.0, 40.0),
                Vec3::ZERO,
            ),
            ..EntityState::default()
        };
        interp.push_snapshot(Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            entities: vec![lift, rider],
            ..Snapshot::default()
        });
        interp.advance_time(1100);
        let ents = interp.interpolate_entities();
        let rider = ents.iter().find(|e| e.number == 5).expect("rider");
        assert!((rider.origin.z - 50.0).abs() < 1e-4, "{:?}", rider.origin);
    }
}
