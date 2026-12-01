//! Pure-Rust id Tech 3 / W:ET entity trajectory evaluation (`BG_EvaluateTrajectory` /
//! `BG_EvaluateTrajectoryDelta`) and snapshot interpolation (`SnapshotInterpolator`) for Issue #18.
//!
//! All coordinates and angles remain in native id Tech 3 **Z-up `f32`** Quake units and degrees.

use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::sync::Arc;

use etgold_net::{
    EntityState, PlayerState, SNAPFLAG_NOT_ACTIVE, SNAPFLAG_SERVERCOUNT, Snapshot, Trajectory,
    TrajectoryType,
};
use etgold_physics::{CONTENTS_BODY, DynamicEntityCollider, angle_vectors};
use glam::{Mat3, Vec3};
use serde::{Deserialize, Serialize};

use crate::splines::SplinePaths;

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

/// `entityType_t::ET_BEAM`.
pub const ET_BEAM: i32 = 5;

/// `entityType_t::ET_BEAM_2` (`misc_beam`: start trajectory in `pos` / `effect1Time`,
/// end trajectory in `apos` / `effect2Time`).
pub const ET_BEAM_2: i32 = 37;

/// Entity flag linking trains together (`EF_PATH_LINK`).
pub const EF_PATH_LINK: i32 = 0x0002_0000;

/// Entity flag for etpro `func_fakebrush` entities (`EF_FAKEBMODEL`): `origin2`/`angles2`
/// carry the brush mins/maxs used by capsule (player) traces in `CG_ClipMoveToEntities`.
pub const EF_FAKEBMODEL: i32 = 0x0001_0000;

/// `EF_NONSOLID_BMODEL`: the `SOLID_BMODEL` is visible but not solid (e.g. unbuilt
/// constructibles).
const EF_NONSOLID_BMODEL: i32 = 0x0000_0002;

/// `entityType_t` values `CG_BuildSolidList` never adds to `cg_solidEntities`.
const ET_ITEM: i32 = 2;
const ET_TELEPORT_TRIGGER: i32 = 9;
const ET_OID_TRIGGER: i32 = 12;
const ET_EBS_FIRETEAM: i32 = 57;
const ET_EBS_SHOUTCAST: i32 = 58;

/// Whether `CG_BuildSolidList` puts `ent` in `cg_solidEntities` (the entities prediction
/// collides with): it must be solid and not a non-solid brush model, an item, a teleport /
/// objective-info trigger or an EBS (fireteam / shoutcast) entity.
#[must_use]
pub fn is_prediction_solid(ent: &EntityState) -> bool {
    if ent.solid == 0 || (ent.solid == SOLID_BMODEL && ent.e_flags & EF_NONSOLID_BMODEL != 0) {
        return false;
    }
    !matches!(
        ent.e_type,
        ET_ITEM | ET_TELEPORT_TRIGGER | ET_OID_TRIGGER | ET_EBS_FIRETEAM | ET_EBS_SHOUTCAST
    )
}

/// Highest regular entity number (`ENTITYNUM_MAX_NORMAL = MAX_GENTITIES - 2`).
pub const ENTITYNUM_MAX_NORMAL: i32 = 1022;

/// Client entity slots (`MAX_CLIENTS`): only these get the `TR_LINEAR_STOP` snapshot lerp.
const MAX_CLIENT_ENTITIES: i32 = 64;

/// `CG_InterpolatePlayerState`: blend two snapshot playerstates at `frac` (`0.0..=1.0` from
/// `prev` to `next`). Origin, velocity, `leanf` and the `bobCycle` (with 8-bit wrap-around) are
/// lerped; view angles are lerped along the shortest arc unless `grab_angles` (local input still
/// owns the angles, `cg_nopredict` / intermission), in which case `prev`'s angles are kept for
/// the caller to overwrite. Every other field comes from `prev`.
#[must_use]
pub fn interpolate_player_state(
    prev: &PlayerState,
    next: &PlayerState,
    frac: f32,
    grab_angles: bool,
) -> PlayerState {
    let mut out = prev.clone();
    let mut next_bob = i64::from(next.bob_cycle);
    if next_bob < i64::from(prev.bob_cycle) {
        next_bob += 256; // handle wraparound
    }
    out.bob_cycle = prev
        .bob_cycle
        .wrapping_add((frac * (next_bob - i64::from(prev.bob_cycle)) as f32) as i32);
    out.origin = prev.origin + (next.origin - prev.origin) * frac;
    if !grab_angles {
        out.viewangles = Vec3::new(
            prev.viewangles.x + shortest_angle_delta(prev.viewangles.x, next.viewangles.x) * frac,
            prev.viewangles.y + shortest_angle_delta(prev.viewangles.y, next.viewangles.y) * frac,
            prev.viewangles.z + shortest_angle_delta(prev.viewangles.z, next.viewangles.z) * frac,
        );
    }
    out.velocity = prev.velocity + (next.velocity - prev.velocity) * frac;
    out.leanf = prev.leanf + frac * (next.leanf - prev.leanf);
    out
}

/// Whether the playerstate cannot be lerped from `prev` to `next` (`CG_SetNextSnap`
/// `cg.nextFrameTeleport`): a playerstate `EF_TELEPORT_BIT` flip, a follow-target change
/// (`ps.clientNum`) or a server restart (`SNAPFLAG_SERVERCOUNT` flip).
#[must_use]
pub fn is_snapshot_teleport(prev: &Snapshot, next: &Snapshot) -> bool {
    ((prev.player_state.e_flags ^ next.player_state.e_flags) & EF_TELEPORT_BIT) != 0
        || prev.player_state.client_num != next.player_state.client_num
        || server_count_changed(prev, next)
}

/// `(a.snapFlags ^ b.snapFlags) & SNAPFLAG_SERVERCOUNT`.
#[must_use]
pub fn server_count_changed(a: &Snapshot, b: &Snapshot) -> bool {
    (a.snap_flags ^ b.snap_flags) & SNAPFLAG_SERVERCOUNT != 0
}

/// Carry a point riding `mover` from `from_time` to `to_time` (`CG_AdjustPositionForMover`).
///
/// Returns the adjusted point and the mover's angular delta (degrees). `pivot` is the point the
/// reference rotates around (`cg.snap->ps.origin`); the mover's own reference origin is its
/// trajectory evaluated at `to_time`, following `splines` for `TR_SPLINE` / `TR_LINEAR_PATH`
/// movers (`effect2Time`). Path-linked train cars (`EF_PATH_LINK`) need their parents: use
/// [`adjust_position_for_mover_num`].
#[must_use]
pub fn adjust_position_for_mover(
    input: Vec3,
    mover: &EntityState,
    from_time: i32,
    to_time: i32,
    pivot: Vec3,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    adjust_position_for_mover_sub_ms(input, mover, from_time, to_time, 0.0, pivot, splines)
}

fn adjust_position_for_mover_sub_ms(
    input: Vec3,
    mover: &EntityState,
    from_time: i32,
    to_time: i32,
    to_sub_ms: f32,
    pivot: Vec3,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    let old = (
        entity_origin_at(mover, from_time, splines),
        entity_angles_at(mover, from_time, splines),
    );
    let new = (
        entity_origin_at_sub_ms(mover, to_time, to_sub_ms, splines),
        entity_angles_at_sub_ms(mover, to_time, to_sub_ms, splines),
    );
    carry_with_mover(input, old, new, pivot)
}

/// `CG_AdjustPositionForMover` once the mover's `(origin, angles)` at both times are known.
///
/// Wraps angular deltas along the shortest circular arc so crossing the `0° / 360°` seam never
/// introduces a ±360° jump, and composes the full 3D orientation delta (`new_axis * old_axis^T`)
/// so pitched / rolled vehicles carry riders without rotational slip.
pub(crate) fn carry_with_mover(
    input: Vec3,
    (old_origin, old_angles): (Vec3, Vec3),
    (origin, angles): (Vec3, Vec3),
    pivot: Vec3,
) -> (Vec3, Vec3) {
    let delta_angles = Vec3::new(
        shortest_angle_delta(old_angles.x, angles.x),
        shortest_angle_delta(old_angles.y, angles.y),
        shortest_angle_delta(old_angles.z, angles.z),
    );
    if delta_angles == Vec3::ZERO {
        return (input + (origin - old_origin), Vec3::ZERO);
    }

    let old_axis = angles_to_axis(old_angles);
    let new_axis = angles_to_axis(angles);
    let local = old_axis.transpose() * (pivot - old_origin);
    let rotated = origin + new_axis * local;
    (input + (rotated - pivot), delta_angles)
}

/// [`carry_with_mover`] pivoting directly on `input` (the rider's actual point on the mover).
#[inline]
#[must_use]
pub(crate) fn carry_point_with_mover(
    input: Vec3,
    old_pose: (Vec3, Vec3),
    new_pose: (Vec3, Vec3),
) -> (Vec3, Vec3) {
    carry_with_mover(input, old_pose, new_pose, input)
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
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    adjust_position_for_mover_num_sorted(
        input, mover_num, entities, false, from_time, to_time, 0.0, pivot, splines,
    )
}

#[allow(clippy::too_many_arguments)]
fn adjust_position_for_mover_num_sorted(
    input: Vec3,
    mover_num: i32,
    entities: &[EntityState],
    sorted: bool,
    from_time: i32,
    to_time: i32,
    to_sub_ms: f32,
    pivot: Vec3,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    if mover_num <= 0 || mover_num >= ENTITYNUM_MAX_NORMAL {
        return (input, Vec3::ZERO);
    }
    match find_entity_sorted(entities, mover_num, sorted).filter(|e| e.e_type == ET_MOVER) {
        // `CG_AddLinkedEntity(cent, qtrue, fromTime / toTime)` for train cars.
        Some(mover) if mover.e_flags & EF_PATH_LINK != 0 => carry_with_mover(
            input,
            entity_transform_at_sorted(mover, from_time, 0.0, entities, sorted, splines),
            entity_transform_at_sorted(mover, to_time, to_sub_ms, entities, sorted, splines),
            pivot,
        ),
        Some(mover) => adjust_position_for_mover_sub_ms(
            input, mover, from_time, to_time, to_sub_ms, pivot, splines,
        ),
        None => (input, Vec3::ZERO),
    }
}

/// Entity `number` in a snapshot's entity list.
///
/// When `sorted` is `true`, `entities` is already known to be sorted by ascending `number`, so
/// a binary-search miss returns `None` immediately without a linear fallback scan.
fn find_entity_sorted(entities: &[EntityState], number: i32, sorted: bool) -> Option<&EntityState> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) if sorted => None,
        // Network snapshots are always sorted by ascending `number`; fall back to a linear
        // lookup only if a synthetic caller passed an unsorted slice.
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

/// `(origin, angles)` of `ent` at `at_time_ms`: its `pos` / `apos` trajectories, or for a
/// path-linked train car (`EF_PATH_LINK`) its place behind its parents in `entities`
/// ([`SplinePaths::linked_entity_transform`], falling back to the trajectories when the chain
/// cannot be resolved).
#[must_use]
pub fn entity_transform_at(
    ent: &EntityState,
    at_time_ms: i32,
    entities: &[EntityState],
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    entity_transform_at_sorted(ent, at_time_ms, 0.0, entities, false, splines)
}

fn entity_transform_at_sorted(
    ent: &EntityState,
    at_time_ms: i32,
    sub_ms: f32,
    entities: &[EntityState],
    sorted: bool,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    splines
        .linked_entity_transform_sub_ms(ent, at_time_ms, sub_ms, |n| {
            find_entity_sorted(entities, n, sorted)
        })
        .unwrap_or_else(|| {
            (
                entity_origin_at_sub_ms(ent, at_time_ms, sub_ms, splines),
                entity_angles_at_sub_ms(ent, at_time_ms, sub_ms, splines),
            )
        })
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

/// `BG_EvaluateTrajectory(tr, atTime, result, isAngle, splinePath)`: like
/// [`bg_evaluate_trajectory_with_gravity`], but `TR_SPLINE` / `TR_LINEAR_PATH` follow the map's
/// spline paths (`spline_path` = `entityState_t.effect2Time`, `is_angle` for `apos`). Unknown
/// or unlinked splines fall back to the linear `trBase + trDelta * frac` approximation.
#[must_use]
pub fn bg_evaluate_trajectory_ex(
    tr: &Trajectory,
    at_time_ms: i32,
    is_angle: bool,
    spline_path: i32,
    splines: &SplinePaths,
    gravity: f32,
) -> Vec3 {
    bg_evaluate_trajectory_ex_sub_ms(tr, at_time_ms, 0.0, is_angle, spline_path, splines, gravity)
}

/// [`bg_evaluate_trajectory_ex`] evaluated at `at_time_ms + sub_ms` (`sub_ms` in `[0.0, 1.0)`).
#[must_use]
pub fn bg_evaluate_trajectory_ex_sub_ms(
    tr: &Trajectory,
    at_time_ms: i32,
    sub_ms: f32,
    is_angle: bool,
    spline_path: i32,
    splines: &SplinePaths,
    gravity: f32,
) -> Vec3 {
    splines
        .evaluate_sub_ms(tr, at_time_ms, sub_ms, is_angle, spline_path)
        .unwrap_or_else(|| {
            bg_evaluate_trajectory_with_gravity_sub_ms(tr, at_time_ms, sub_ms, gravity)
        })
}

/// `BG_EvaluateTrajectory(&es->pos, time, .., qfalse, es->effect2Time)`.
#[must_use]
pub fn entity_origin_at(ent: &EntityState, at_time_ms: i32, splines: &SplinePaths) -> Vec3 {
    entity_origin_at_sub_ms(ent, at_time_ms, 0.0, splines)
}

/// [`entity_origin_at`] evaluated at `at_time_ms + sub_ms`.
#[must_use]
pub fn entity_origin_at_sub_ms(
    ent: &EntityState,
    at_time_ms: i32,
    sub_ms: f32,
    splines: &SplinePaths,
) -> Vec3 {
    bg_evaluate_trajectory_ex_sub_ms(
        &ent.pos,
        at_time_ms,
        sub_ms,
        false,
        ent.effect2_time,
        splines,
        DEFAULT_GRAVITY,
    )
}

/// `BG_EvaluateTrajectory(&es->apos, time, .., qtrue, es->effect2Time)`.
#[must_use]
pub fn entity_angles_at(ent: &EntityState, at_time_ms: i32, splines: &SplinePaths) -> Vec3 {
    entity_angles_at_sub_ms(ent, at_time_ms, 0.0, splines)
}

/// [`entity_angles_at`] evaluated at `at_time_ms + sub_ms`.
#[must_use]
pub fn entity_angles_at_sub_ms(
    ent: &EntityState,
    at_time_ms: i32,
    sub_ms: f32,
    splines: &SplinePaths,
) -> Vec3 {
    bg_evaluate_trajectory_ex_sub_ms(
        &ent.apos,
        at_time_ms,
        sub_ms,
        true,
        ent.effect2_time,
        splines,
        DEFAULT_GRAVITY,
    )
}

/// Start and end world points (id Tech 3 Z-up) of an `ET_BEAM` (`CG_Beam`) or `ET_BEAM_2`
/// (`CG_Beam_2` / `misc_beam`) entity at `at_time_ms`.
///
/// - `ET_BEAM_2`: evaluates `pos` with spline `effect1Time` and `apos` (as a world position,
///   `isAngle = qfalse`) with spline `effect2Time`; `origin2` is unused on `misc_beam`.
/// - `ET_BEAM`: uses `pos.trBase` and `origin2`.
#[must_use]
pub fn beam_endpoints_at(
    ent: &EntityState,
    at_time_ms: i32,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    if ent.e_type == ET_BEAM_2 {
        let start = bg_evaluate_trajectory_ex(
            &ent.pos,
            at_time_ms,
            false,
            ent.effect1_time,
            splines,
            DEFAULT_GRAVITY,
        );
        let end = bg_evaluate_trajectory_ex(
            &ent.apos,
            at_time_ms,
            false,
            ent.effect2_time,
            splines,
            DEFAULT_GRAVITY,
        );
        (start, end)
    } else {
        (ent.pos.tr_base, ent.origin2)
    }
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
    bg_evaluate_trajectory_with_gravity_sub_ms(tr, at_time_ms, 0.0, gravity)
}

/// [`bg_evaluate_trajectory_with_gravity`] evaluated at `at_time_ms + sub_ms` (`sub_ms` in
/// `[0.0, 1.0)`), subtracting integer timestamps before adding `sub_ms` so high-uptime servers
/// keep full `f32` precision.
#[must_use]
pub fn bg_evaluate_trajectory_with_gravity_sub_ms(
    tr: &Trajectory,
    at_time_ms: i32,
    sub_ms: f32,
    gravity: f32,
) -> Vec3 {
    let sub = if sub_ms.is_finite() { sub_ms } else { 0.0 };
    // Subtract in `i64` before casting to `f32`: repurposed/bit-packed `tr_time` fields (e.g.
    // `ET_EBS_FIRETEAM` / `ET_EBS_SHOUTCAST` or extreme timestamps) can differ from `at_time_ms`
    // by more than `i32::MAX`, while normal high-uptime timestamps keep full `f32` precision.
    let elapsed_ms = (i64::from(at_time_ms) - i64::from(tr.tr_time)) as f32 + sub;
    match tr.tr_type {
        TrajectoryType::Stationary
        | TrajectoryType::Interpolate
        | TrajectoryType::GravityPaused => tr.tr_base,
        TrajectoryType::Linear => {
            let delta_time = elapsed_ms * 0.001;
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::LinearStop => {
            // `bg_misc.c` clamps to `trTime + trDuration` unconditionally: an idle `misc_mg42` /
            // AA gun spawns with `trDuration = 0` and `trDelta = angles`, so it must stay at
            // `trBase` instead of spinning at `angles` deg/sec.
            let clamped = elapsed_ms.min(tr.tr_duration as f32);
            let delta_time = (clamped * 0.001).max(0.0);
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::LinearStopBack => {
            let mut clamped = elapsed_ms;
            if tr.tr_duration > 0 {
                clamped = clamped.min(tr.tr_duration as f32);
            }
            let delta_time = ((tr.tr_duration as f32 - clamped) * 0.001).max(0.0);
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::Sine => {
            if tr.tr_duration <= 0 {
                return tr.tr_base;
            }
            let delta_time = elapsed_ms / tr.tr_duration as f32;
            let phase = (delta_time * TAU).sin();
            tr.tr_base + tr.tr_delta * phase
        }
        TrajectoryType::Gravity => {
            let delta_time = elapsed_ms * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            result.z -= 0.5 * gravity * delta_time * delta_time;
            result
        }
        TrajectoryType::GravityLow => {
            let delta_time = elapsed_ms * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            // Exact W:ET `TR_GRAVITY_LOW` uses 30% of default gravity.
            result.z -= 0.5 * (gravity * 0.3) * delta_time * delta_time;
            result
        }
        TrajectoryType::GravityFloat => {
            let delta_time = elapsed_ms * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            // Exact W:ET `TR_GRAVITY_FLOAT` (`bg_misc.c`): 20% gravity with linear `delta_time`.
            result.z -= 0.5 * (gravity * 0.2) * delta_time;
            result
        }
        TrajectoryType::Accelerate => {
            let mut delta_time = (elapsed_ms * 0.001).max(0.0);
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
            let mut delta_time = (elapsed_ms * 0.001).max(0.0);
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
            let frac = (elapsed_ms / tr.tr_duration as f32).clamp(0.0, 1.0);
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
    let elapsed_ms = i64::from(at_time_ms) - i64::from(tr.tr_time);
    match tr.tr_type {
        TrajectoryType::Stationary
        | TrajectoryType::Interpolate
        | TrajectoryType::GravityPaused => Vec3::ZERO,
        TrajectoryType::Linear => tr.tr_delta,
        TrajectoryType::LinearStop => {
            if elapsed_ms < 0 || elapsed_ms > i64::from(tr.tr_duration) {
                Vec3::ZERO
            } else {
                tr.tr_delta
            }
        }
        TrajectoryType::LinearStopBack => {
            if elapsed_ms < 0 || (tr.tr_duration > 0 && elapsed_ms >= i64::from(tr.tr_duration)) {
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
            let delta_time = elapsed_ms as f32 / tr.tr_duration as f32;
            let phase = (delta_time * TAU).cos() * (TAU / duration_s);
            tr.tr_delta * phase
        }
        TrajectoryType::Gravity => {
            let delta_time = elapsed_ms as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= gravity * delta_time;
            vel
        }
        TrajectoryType::GravityLow => {
            let delta_time = elapsed_ms as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= (gravity * 0.3) * delta_time;
            vel
        }
        TrajectoryType::GravityFloat => {
            let delta_time = elapsed_ms as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= (gravity * 0.2) * delta_time;
            vel
        }
        TrajectoryType::Accelerate => {
            if elapsed_ms < 0 {
                return Vec3::ZERO;
            }
            let delta_time = elapsed_ms as f32 * 0.001;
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
            if elapsed_ms < 0 {
                return Vec3::ZERO;
            }
            let delta_time = elapsed_ms as f32 * 0.001;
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
            if tr.tr_duration <= 0 || elapsed_ms < 0 || elapsed_ms >= i64::from(tr.tr_duration) {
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
    cg_time_sub_ms: f32,
    frame_interpolation: f32,
    this_frame_teleport: bool,
    skipped_snaps: Vec<Snapshot>,
    gravity: f32,
    splines: Arc<SplinePaths>,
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
            cg_time_sub_ms: 0.0,
            frame_interpolation: 0.0,
            this_frame_teleport: false,
            skipped_snaps: Vec::new(),
            gravity: DEFAULT_GRAVITY,
            splines: Arc::default(),
        }
    }

    /// Install the current map's spline paths (kept across [`Self::reset`]) used for
    /// `TR_SPLINE` / `TR_LINEAR_PATH` entities.
    pub fn set_splines(&mut self, splines: Arc<SplinePaths>) {
        self.splines = splines;
    }

    /// The current map's spline paths.
    #[must_use]
    pub fn splines(&self) -> &Arc<SplinePaths> {
        &self.splines
    }

    /// Clear all buffered snapshots and reset interpolation timers.
    pub fn reset(&mut self) {
        self.snap = None;
        self.next_snap = None;
        self.queue.clear();
        self.cg_time = 0;
        self.cg_time_sub_ms = 0.0;
        self.frame_interpolation = 0.0;
        self.this_frame_teleport = false;
        self.skipped_snaps.clear();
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

    /// `cg.thisFrameTeleport`: the snapshot promoted into `snap` on this frame teleported
    /// relative to the previous `snap`.
    #[must_use]
    pub const fn this_frame_teleport(&self) -> bool {
        self.this_frame_teleport
    }

    /// Intermediate snapshots that were promoted and immediately superseded during the latest
    /// [`Self::advance_time`] call, so single-snapshot `freeAfterEvent` entity events are not
    /// lost across frame hitches or multi-snapshot bursts.
    pub fn take_skipped_snaps(&mut self) -> Vec<Snapshot> {
        std::mem::take(&mut self.skipped_snaps)
    }

    /// `cg.nextFrameTeleport`: the playerstate must hard-cut from `snap` to `next_snap`
    /// (see [`is_snapshot_teleport`]). `false` without a `next_snap`.
    #[must_use]
    pub fn next_frame_teleport(&self) -> bool {
        match (&self.snap, &self.next_snap) {
            (Some(a), Some(b)) => is_snapshot_teleport(a, b),
            _ => false,
        }
    }

    /// Blend `snap.ps` toward `next_snap.ps` at the current `cg_time`
    /// (`CG_InterpolatePlayerState`); `None` before the first snapshot. Returns the snapshot
    /// playerstate unchanged across a [`Self::next_frame_teleport`] or without a `next_snap`.
    #[must_use]
    pub fn interpolated_player_state(&self, grab_angles: bool) -> Option<PlayerState> {
        let prev = self.snap.as_ref()?;
        match &self.next_snap {
            Some(next)
                if next.server_time > prev.server_time && !is_snapshot_teleport(prev, next) =>
            {
                let frac = (((i64::from(self.cg_time) - i64::from(prev.server_time)) as f32
                    + self.cg_time_sub_ms)
                    / (i64::from(next.server_time) - i64::from(prev.server_time)) as f32)
                    .clamp(0.0, 1.0);
                Some(interpolate_player_state(
                    &prev.player_state,
                    &next.player_state,
                    frac,
                    grab_angles,
                ))
            }
            _ => Some(prev.player_state.clone()),
        }
    }

    /// Push a newly decoded server [`Snapshot`] into the interpolation buffer.
    ///
    /// Invalid and `SNAPFLAG_NOT_ACTIVE` snapshots (the server is still loading or the client
    /// is not yet in the game) are dropped. Snapshots older than the newest queued `server_time`
    /// are ignored, except across a `SNAPFLAG_SERVERCOUNT` flip (server restart) where the
    /// buffer restarts from the new snapshot.
    pub fn push_snapshot(&mut self, snap: Snapshot) {
        if !snap.valid || snap.snap_flags & SNAPFLAG_NOT_ACTIVE != 0 {
            return;
        }

        if let Some(latest) = self
            .queue
            .back()
            .or(self.next_snap.as_ref())
            .or(self.snap.as_ref())
            && server_count_changed(latest, &snap)
            && snap.server_time <= latest.server_time
        {
            self.snap = None;
            self.next_snap = None;
            self.queue.clear();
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
        self.advance_time_sub_ms(target_cg_time, 0.0);
    }

    /// Advances interpolation time to `target_cg_time + sub_ms` (`sub_ms` in `[0.0, 1.0)`),
    /// eliminating 1 ms staircase quantization on remote entities at high render FPS (`> 200 FPS`).
    pub fn advance_time_sub_ms(&mut self, target_cg_time: i32, sub_ms: f32) {
        self.cg_time = target_cg_time;
        self.this_frame_teleport = false;
        self.skipped_snaps.clear();

        // Roll forward while `cg_time` has passed `next_snap.server_time`.
        let mut promoted_any = false;
        while let Some(next_time) = self.next_snap.as_ref().map(|s| s.server_time) {
            if self.cg_time >= next_time {
                if let Some(promoted) = self.next_snap.take() {
                    if let Some(prev) = self.snap.replace(promoted) {
                        if let Some(cur) = self.snap.as_ref()
                            && is_snapshot_teleport(&prev, cur)
                        {
                            self.this_frame_teleport = true;
                        }
                        if promoted_any {
                            self.skipped_snaps.push(prev);
                        }
                    }
                    promoted_any = true;
                }
                self.next_snap = self.queue.pop_front();
            } else {
                break;
            }
        }

        let sub = if sub_ms.is_finite() {
            sub_ms.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.cg_time_sub_ms = sub;
        match (&self.snap, &self.next_snap) {
            (Some(s0), Some(s1)) => {
                let span = i64::from(s1.server_time) - i64::from(s0.server_time);
                if span > 0 {
                    let frac = ((i64::from(self.cg_time) - i64::from(s0.server_time)) as f32 + sub)
                        / span as f32;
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
        let mut out = Vec::new();
        self.interpolate_entities_into(&mut out);
        out
    }

    /// Interpolate all entities from `(snap, next_snap)` into `out`, clearing and reusing its
    /// existing allocation across frames.
    pub fn interpolate_entities_into(&self, out: &mut Vec<InterpolatedEntity>) {
        out.clear();
        let Some(snap) = &self.snap else {
            return;
        };

        let next_entities = self
            .next_snap
            .as_ref()
            .map_or(&[][..], |ns| ns.entities.as_slice());

        let snap_dt_sec = self
            .next_snap
            .as_ref()
            .map(|ns| {
                ((i64::from(ns.server_time) - i64::from(snap.server_time)) as f32 * 0.001)
                    .max(0.001)
            })
            .unwrap_or(0.05);

        let frac = self.frame_interpolation;
        let cg_time = self.cg_time;
        let cg_sub_ms = self.cg_time_sub_ms;
        let next_time = self
            .next_snap
            .as_ref()
            .map_or(snap.server_time, |ns| ns.server_time);
        // A server restart invalidates every entity's history: hard-cut everything.
        let restarted = self
            .next_snap
            .as_ref()
            .is_some_and(|ns| server_count_changed(snap, ns));

        // Network snapshots are always sorted by ascending `number`, enabling an O(N)
        // zero-allocation two-pointer merge and O(log N) miss-fast `find_entity_sorted` lookups;
        // fall back to linear lookup only if a synthetic caller supplied unsorted entities.
        let snap_sorted = snap.entities.windows(2).all(|w| w[0].number < w[1].number);
        let use_two_pointer = !restarted
            && !next_entities.is_empty()
            && snap_sorted
            && next_entities.windows(2).all(|w| w[0].number < w[1].number);
        let mut next_idx = 0usize;

        out.reserve(snap.entities.len());

        for ent in &snap.entities {
            // Only entities present in both `snap` and `next_snap` interpolate
            // (`CG_SetNextSnap` `cent->currentValid`).
            let next_ent = if restarted || next_entities.is_empty() {
                None
            } else if use_two_pointer {
                while next_idx < next_entities.len() && next_entities[next_idx].number < ent.number
                {
                    next_idx += 1;
                }
                if next_idx < next_entities.len() && next_entities[next_idx].number == ent.number {
                    let matched = &next_entities[next_idx];
                    next_idx += 1;
                    Some(matched)
                } else {
                    None
                }
            } else {
                next_entities.iter().find(|n| n.number == ent.number)
            };
            let teleported =
                next_ent.is_some_and(|n| ((ent.e_flags ^ n.e_flags) & EF_TELEPORT_BIT) != 0);

            let can_lerp = !teleported && next_ent.is_some();
            // `CG_CalcEntityLerpPositions`: `TR_INTERPOLATE`, plus the ET:Legacy jitter fix that
            // also lerps linearly extrapolated (`TR_LINEAR_STOP`) clients between snapshots.
            let lerp_pos = can_lerp
                && (ent.pos.tr_type == TrajectoryType::Interpolate
                    || (ent.pos.tr_type == TrajectoryType::LinearStop
                        && (0..MAX_CLIENT_ENTITIES).contains(&ent.number)));
            let lerp_apos =
                can_lerp && (lerp_pos || ent.apos.tr_type == TrajectoryType::Interpolate);

            let splines = &*self.splines;
            // `CG_Beam_2` (`ET_BEAM_2` / `misc_beam`) tracks the start endpoint's spline in
            // `effect1Time` and the end endpoint (`apos`) in `effect2Time`.
            let pos_spline = if ent.e_type == ET_BEAM_2 {
                ent.effect1_time
            } else {
                ent.effect2_time
            };
            let eval = |tr: &Trajectory, time: i32, sub_ms: f32, is_angle: bool| {
                let spline = if is_angle {
                    ent.effect2_time
                } else {
                    pos_spline
                };
                bg_evaluate_trajectory_ex_sub_ms(
                    tr,
                    time,
                    sub_ms,
                    is_angle,
                    spline,
                    splines,
                    self.gravity,
                )
            };
            let (origin, velocity) = if lerp_pos {
                let next = next_ent.expect("checked is_some above");
                let a = eval(&ent.pos, snap.server_time, 0.0, false);
                let b = eval(&next.pos, next_time, 0.0, false);
                (a.lerp(b, frac), (b - a) / snap_dt_sec)
            } else {
                let mut origin = eval(&ent.pos, cg_time, cg_sub_ms, false);
                // Adjust for riding a mover if it wasn't rolled into the predicted player state.
                if ent.number != snap.player_state.client_num {
                    origin = adjust_position_for_mover_num_sorted(
                        origin,
                        ent.ground_entity_num,
                        &snap.entities,
                        snap_sorted,
                        snap.server_time,
                        cg_time,
                        cg_sub_ms,
                        snap.player_state.origin,
                        splines,
                    )
                    .0;
                }
                (
                    origin,
                    bg_evaluate_trajectory_delta_with_gravity(&ent.pos, cg_time, self.gravity),
                )
            };

            // `CG_AddLinkedEntity(cent, qfalse, cg.time)`: train cars follow their parents.
            let linked = splines.linked_entity_transform_sub_ms(ent, cg_time, cg_sub_ms, |n| {
                find_entity_sorted(&snap.entities, n, snap_sorted)
            });
            let origin = linked.map_or(origin, |(o, _)| o);

            let angles = if let Some((_, raw)) = linked {
                Vec3::new(
                    normalize_angle_360(raw.x),
                    normalize_angle_360(raw.y),
                    normalize_angle_360(raw.z),
                )
            } else if lerp_apos {
                let next = next_ent.expect("checked is_some above");
                lerp_angles(
                    eval(&ent.apos, snap.server_time, 0.0, true),
                    eval(&next.apos, next_time, 0.0, true),
                    frac,
                )
            } else {
                let raw = eval(&ent.apos, cg_time, cg_sub_ms, true);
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
                state: *ent,
            });
        }
    }

    /// Build [`DynamicEntityCollider`] descriptors from the current interpolated entities for use
    /// with `etgold_physics::CompositeWorld` during client-side prediction.
    ///
    /// Prediction always traces capsules (`CG_TraceCapsule`), so `EF_FAKEBMODEL` boxes take
    /// their bounds from `origin2`/`angles2` as `CG_ClipMoveToEntities(capsule = qtrue)` does.
    /// Like the reference, boxes (players included) are temp *boxes* (`trap_CM_TempBoxModel`,
    /// capsule vs. box) at their interpolated origin (`cent->lerpOrigin`); brush models are
    /// re-evaluated at the snapshot time by prediction.
    ///
    /// Skips the local player's own entity (`local_client_num`) and everything
    /// `CG_BuildSolidList` keeps out of `cg_solidEntities` ([`is_prediction_solid`]).
    #[must_use]
    pub fn build_dynamic_colliders(
        &self,
        interpolated: &[InterpolatedEntity],
        local_client_num: i32,
    ) -> Vec<DynamicEntityCollider> {
        let mut colliders = Vec::new();
        self.build_dynamic_colliders_into(interpolated, local_client_num, &mut colliders);
        colliders
    }

    /// Populate `out` with [`DynamicEntityCollider`] descriptors, reusing its allocation across
    /// frames.
    pub fn build_dynamic_colliders_into(
        &self,
        interpolated: &[InterpolatedEntity],
        local_client_num: i32,
        out: &mut Vec<DynamicEntityCollider>,
    ) {
        out.clear();
        for ent in interpolated {
            if ent.number == local_client_num || !is_prediction_solid(&ent.state) {
                continue;
            }
            if let Some(model_idx) = ent.inline_model_index {
                out.push(DynamicEntityCollider::InlineModel {
                    entity_num: ent.number,
                    model_idx,
                    origin: ent.origin,
                    angles_deg: ent.angles,
                });
            } else if let Some((mut mins, mut maxs)) = decode_packed_solid_bounds(ent.state.solid) {
                if (ent.state.e_flags & EF_FAKEBMODEL) != 0 {
                    mins = ent.state.origin2;
                    maxs = ent.state.angles2;
                }
                out.push(DynamicEntityCollider::TempBox {
                    entity_num: ent.number,
                    origin: ent.origin,
                    mins,
                    maxs,
                    contents: CONTENTS_BODY,
                });
            }
        }
    }
}

/// `EF_TAGCONNECT` (`= EF_MOUNTEDTANK`): the entity rides a tag of its `CS_TAGCONNECTS`
/// parent (`CG_AddEntityToTag`).
pub const EF_TAGCONNECT: i32 = 0x0000_8000;

/// `AnglesToAxis`: `[forward, left, up]` columns for `[pitch, yaw, roll]` degrees.
#[must_use]
pub fn angles_to_axis(angles_deg: Vec3) -> Mat3 {
    let (forward, right, up) = angle_vectors(angles_deg);
    Mat3::from_cols(forward, -right, up)
}

/// `AxisToAngles`: `[pitch, yaw, roll]` degrees of an orthonormal `[forward, left, up]` basis
/// (the inverse of [`angles_to_axis`]).
#[must_use]
pub fn axis_to_angles(axis: Mat3) -> Vec3 {
    let forward = axis.x_axis;
    let pitch = (-forward.z).atan2(forward.x.hypot(forward.y)).to_degrees();
    let (yaw, roll) = if forward.x.hypot(forward.y) > 1e-6 {
        (
            forward.y.atan2(forward.x).to_degrees(),
            axis.y_axis.z.atan2(axis.z_axis.z).to_degrees(),
        )
    } else {
        // Looking straight up / down: fold the roll into the yaw.
        ((-axis.y_axis.x).atan2(axis.y_axis.y).to_degrees(), 0.0)
    };
    Vec3::new(pitch, yaw, roll)
}

/// `CG_AddEntityToTag` / `CG_PositionEntityOnTag`: the world pose of an entity riding a tag of
/// its parent.
///
/// `parent_origin` / `parent_axis` are the parent's render pose (`refEnt.origin` / `axis`);
/// `tag` is the parent model's tag (`trap_R_LerpTag`: origin and `[forward, left, up]` axis in
/// model space; pass `None` for a missing tag, which sits on the parent origin with its axis).
/// Non-player children (`is_player == false`) turn with the tag: their own `angles` rotate
/// about the tag axis unless `face_own_angles` (`entityState.density != 0`), when they keep
/// their own world angles. Returns `(origin, angles)`.
#[must_use]
pub fn attach_to_tag(
    parent_origin: Vec3,
    parent_axis: Mat3,
    tag: Option<(Vec3, Mat3)>,
    angles: Vec3,
    face_own_angles: bool,
    is_player: bool,
) -> (Vec3, Vec3) {
    let (tag_origin, tag_axis) = tag.unwrap_or((Vec3::ZERO, Mat3::IDENTITY));
    let origin = parent_origin + parent_axis * tag_origin;
    if is_player || face_own_angles {
        return (origin, angles);
    }
    let world_tag_axis = parent_axis * tag_axis;
    (
        origin,
        axis_to_angles(world_tag_axis * angles_to_axis(angles)),
    )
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

        // TR_LINEAR_STOP with `trDuration = 0` (idle `misc_mg42` / `ET_AAGUN` `apos`, whose
        // `trDelta` holds the spawn angles) never moves off `trBase`.
        let idle_gun = make_tr(
            TrajectoryType::LinearStop,
            0,
            0,
            Vec3::new(0.0, 90.0, 0.0),
            Vec3::new(0.0, 90.0, 0.0),
        );
        assert_eq!(bg_evaluate_trajectory(&idle_gun, 0), Vec3::new(0.0, 90.0, 0.0));
        assert_eq!(bg_evaluate_trajectory(&idle_gun, 600_000), Vec3::new(0.0, 90.0, 0.0));
        assert_eq!(bg_evaluate_trajectory_delta(&idle_gun, 600_000), Vec3::ZERO);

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

        let mut e1_b = e1_a;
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
        let door_b = door_a;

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
    fn dynamic_colliders_skip_triggers_items_and_nonsolid_bmodels() {
        // `CG_BuildSolidList`: items, teleport / objective triggers, EBS entities and
        // `EF_NONSOLID_BMODEL` brush models never block prediction; everything else solid does.
        let mut interp = SnapshotInterpolator::new();
        let box_solid =
            encode_packed_solid_bounds(Vec3::new(-18.0, -18.0, -24.0), Vec3::new(18.0, 18.0, 48.0));
        let ent = |number: i32, e_type: i32, solid: i32, e_flags: i32| EntityState {
            number,
            e_type,
            solid,
            e_flags,
            modelindex: if solid == SOLID_BMODEL { 3 } else { 0 },
            ..EntityState::default()
        };
        let entities = vec![
            // ET_PLAYER: solid.
            ent(1, 1, box_solid, 0),
            // Item, teleporter, objective info trigger, shoutcast marker: trigger list only.
            ent(2, ET_ITEM, box_solid, 0),
            ent(3, ET_TELEPORT_TRIGGER, SOLID_BMODEL, 0),
            ent(4, ET_OID_TRIGGER, SOLID_BMODEL, 0),
            ent(5, ET_EBS_SHOUTCAST, box_solid, 0),
            // A non-solid door is skipped, a solid one is not.
            ent(6, ET_MOVER, SOLID_BMODEL, EF_NONSOLID_BMODEL),
            ent(7, ET_MOVER, SOLID_BMODEL, 0),
            // ET_CONSTRUCTIBLE goes to both lists and stays solid.
            ent(8, 33, SOLID_BMODEL, 0),
            // Not solid at all.
            ent(9, 0, 0, 0),
        ];
        for (message_num, server_time) in [(1, 1000), (2, 1100)] {
            interp.push_snapshot(Snapshot {
                server_time,
                message_num,
                valid: true,
                entities: entities.clone(),
                ..Snapshot::default()
            });
        }
        interp.advance_time(1050);
        let ents = interp.interpolate_entities();
        let collider_nums = |local: i32| {
            let mut nums: Vec<i32> = interp
                .build_dynamic_colliders(&ents, local)
                .iter()
                .map(|c| match *c {
                    DynamicEntityCollider::TempBox { entity_num, .. }
                    | DynamicEntityCollider::InlineModel { entity_num, .. } => entity_num,
                })
                .collect();
            nums.sort_unstable();
            nums
        };
        assert_eq!(collider_nums(0), vec![1, 7, 8]);
        // The local player's own entity is never a collider.
        assert_eq!(collider_nums(1), vec![7, 8]);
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
        let none = SplinePaths::default();
        let (out, delta) = adjust_position_for_mover(
            Vec3::new(5.0, 6.0, 40.0),
            &lift,
            1000,
            1100,
            Vec3::ZERO,
            &none,
        );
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
        let (out, delta) = adjust_position_for_mover(rider, &turntable, 0, 1000, rider, &none);
        assert!((delta.y - 90.0).abs() < 1e-4);
        assert!(
            (out - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3,
            "{out:?}"
        );

        // Non-movers, the world and out-of-range numbers are left alone.
        let ents = [lift];
        let p = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(
            adjust_position_for_mover_num(p, 0, &ents, 1000, 1100, p, &none).0,
            p
        );
        assert_eq!(
            adjust_position_for_mover_num(p, 7, &ents, 1000, 1100, p, &none).0,
            p
        );
        assert_eq!(
            adjust_position_for_mover_num(p, ENTITYNUM_MAX_NORMAL, &ents, 1000, 1100, p, &none).0,
            p
        );
    }

    /// Straight spline node `a` (0,0,0) -> `b` (0,256,0) and its end node.
    fn straight_splines() -> Arc<SplinePaths> {
        let entities: [&[(&str, &str)]; 2] = [
            &[
                ("classname", "info_train_spline_main"),
                ("targetname", "a"),
                ("target", "b"),
                ("origin", "0 0 0"),
            ],
            &[
                ("classname", "info_train_spline_main"),
                ("targetname", "b"),
                ("origin", "0 256 0"),
            ],
        ];
        let splines = SplinePaths::from_map_entities(entities.iter().map(|e| e.iter().copied()));
        Arc::new(splines)
    }

    #[test]
    fn spline_movers_follow_cs_splines_paths_for_render_and_rider_carry() {
        let splines = straight_splines();
        // `TR_SPLINE` along node 1 over 1s; the bogus linear trDelta must be ignored.
        let truck = EntityState {
            number: 60,
            e_type: ET_MOVER,
            effect2_time: 1,
            pos: make_tr(
                TrajectoryType::Spline,
                1000,
                1000,
                Vec3::ZERO,
                Vec3::new(999.0, 0.0, 0.0),
            ),
            apos: make_tr(TrajectoryType::Spline, 1000, 1000, Vec3::ZERO, Vec3::ZERO),
            ..EntityState::default()
        };
        let origin = entity_origin_at(&truck, 1500, &splines);
        assert!(
            (origin - Vec3::new(0.0, 128.0, 0.0)).length() < 1e-3,
            "{origin}"
        );
        let angles = entity_angles_at(&truck, 1500, &splines);
        assert!((angles.y - 90.0).abs() < 1e-3, "{angles}");
        // Without spline data the linear fallback is kept.
        let none = SplinePaths::default();
        let fallback = entity_origin_at(&truck, 1500, &none);
        assert!((fallback.x - 499.5).abs() < 1e-3);

        // Rider carry follows the spline (+Y), not the linear trDelta (+X).
        let rider = Vec3::new(0.0, 64.0, 40.0);
        let (carried, _) = adjust_position_for_mover(rider, &truck, 1250, 1500, rider, &splines);
        assert!(
            (carried - Vec3::new(0.0, 128.0, 40.0)).length() < 1e-3,
            "{carried}"
        );

        // The interpolator renders the truck on the path.
        let mut interp = SnapshotInterpolator::new();
        interp.set_splines(Arc::clone(&splines));
        for (message_num, server_time) in [(1, 1000), (2, 2000)] {
            interp.push_snapshot(Snapshot {
                server_time,
                message_num,
                valid: true,
                entities: vec![truck],
                ..Snapshot::default()
            });
        }
        interp.advance_time(1750);
        let ents = interp.interpolate_entities();
        let on_path = ents[0].origin;
        assert!((on_path - Vec3::new(0.0, 192.0, 0.0)).length() < 1e-3);
        assert!((ents[0].angles.y - 90.0).abs() < 1e-3);
    }

    #[test]
    fn path_linked_train_cars_render_and_carry_riders_behind_their_head() {
        // #142 `EF_PATH_LINK`: a `TR_LINEAR_PATH` engine on node 1 (+Y, 256 units over 1 s)
        // pulling one car that spans 64 units backwards (`attachtotrain engine -64`).
        let splines = straight_splines();
        let engine = EntityState {
            number: 70,
            e_type: ET_MOVER,
            effect2_time: 1,
            pos: make_tr(
                TrajectoryType::LinearPath,
                1000,
                1000,
                Vec3::ZERO,
                Vec3::ZERO,
            ),
            ..EntityState::default()
        };
        let car = EntityState {
            number: 71,
            e_type: ET_MOVER,
            e_flags: EF_PATH_LINK,
            torso_anim: 70,
            angles2: Vec3::new(-64.0, 0.0, 0.0),
            // Bogus own trajectory: a linked car must ignore it while the train moves.
            pos: make_tr(
                TrajectoryType::Linear,
                1000,
                0,
                Vec3::ZERO,
                Vec3::new(500.0, 0.0, 0.0),
            ),
            ..EntityState::default()
        };
        let ents = [engine, car];

        let (origin, angles) = entity_transform_at(&car, 1500, &ents, &splines);
        assert!(
            (origin - Vec3::new(0.0, 128.0, 0.0)).length() < 1e-3,
            "{origin}"
        );
        // A negative span faces `vectoangles(back - front)`: -Y, yaw 270.
        assert!((angles.y - 270.0).abs() < 1e-3, "{angles}");
        // Unlinked movers keep their trajectories.
        assert_eq!(
            entity_transform_at(&engine, 1500, &ents, &splines).0,
            entity_origin_at(&engine, 1500, &splines)
        );

        // A rider on the car is carried along the path, not along the car's own trDelta.
        let rider = Vec3::new(0.0, 64.0, 40.0);
        let (carried, delta_angles) =
            adjust_position_for_mover_num(rider, 71, &ents, 1250, 1500, rider, &splines);
        assert!(
            (carried - Vec3::new(0.0, 128.0, 40.0)).length() < 1e-3,
            "{carried}"
        );
        assert!(delta_angles.length() < 1e-3);

        let mut interp = SnapshotInterpolator::new();
        interp.set_splines(Arc::clone(&splines));
        for (message_num, server_time) in [(1, 1000), (2, 2000)] {
            interp.push_snapshot(Snapshot {
                server_time,
                message_num,
                valid: true,
                entities: ents.to_vec(),
                ..Snapshot::default()
            });
        }
        interp.advance_time(1750);
        let rendered = interp.interpolate_entities();
        let car_out = rendered.iter().find(|e| e.number == 71).unwrap();
        assert!(
            (car_out.origin - Vec3::new(0.0, 192.0, 0.0)).length() < 1e-3,
            "{}",
            car_out.origin
        );
        assert!(
            (car_out.angles.y - 270.0).abs() < 1e-3,
            "{}",
            car_out.angles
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

    fn ps_snapshot(server_time: i32, client_num: i32, x: f32, flags: u8) -> Snapshot {
        Snapshot {
            server_time,
            message_num: server_time / 50,
            snap_flags: flags,
            valid: true,
            player_state: PlayerState {
                client_num,
                origin: Vec3::new(x, 0.0, 0.0),
                ..PlayerState::default()
            },
            entities: vec![EntityState {
                number: 3,
                pos: make_tr(
                    TrajectoryType::Interpolate,
                    0,
                    0,
                    Vec3::new(x, 0.0, 0.0),
                    Vec3::ZERO,
                ),
                ..EntityState::default()
            }],
            ..Snapshot::default()
        }
    }

    #[test]
    fn interpolate_player_state_lerps_origin_angles_bob_and_lean() {
        let prev = PlayerState {
            origin: Vec3::new(0.0, 0.0, 10.0),
            velocity: Vec3::new(100.0, 0.0, 0.0),
            viewangles: Vec3::new(0.0, 350.0, 0.0),
            bob_cycle: 250,
            leanf: 0.0,
            weapon: 3,
            ..PlayerState::default()
        };
        let next = PlayerState {
            origin: Vec3::new(40.0, 0.0, 10.0),
            velocity: Vec3::new(200.0, 0.0, 0.0),
            viewangles: Vec3::new(10.0, 10.0, 0.0),
            bob_cycle: 6,
            leanf: 1.0,
            weapon: 8,
            ..PlayerState::default()
        };
        let out = interpolate_player_state(&prev, &next, 0.25, false);
        assert!((out.origin.x - 10.0).abs() < 1e-5);
        assert!((out.velocity.x - 125.0).abs() < 1e-4);
        assert!((out.viewangles.x - 2.5).abs() < 1e-5);
        // Shortest arc 350 -> 10 (+20 degrees), not -340.
        assert!(
            (out.viewangles.y - 355.0).abs() < 1e-4,
            "{}",
            out.viewangles.y
        );
        // bobCycle 250 -> 6 wraps through 256: 250 + 0.25 * 12 = 253.
        assert_eq!(out.bob_cycle, 253);
        assert!((out.leanf - 0.25).abs() < 1e-6);
        assert_eq!(out.weapon, 3, "non-lerped fields come from prev");

        let grabbed = interpolate_player_state(&prev, &next, 0.5, true);
        assert_eq!(grabbed.viewangles, prev.viewangles);
    }

    #[test]
    fn follow_switch_hard_cuts_the_playerstate() {
        let mut interp = SnapshotInterpolator::new();
        interp.push_snapshot(ps_snapshot(1000, 4, 0.0, 0));
        interp.push_snapshot(ps_snapshot(1050, 4, 100.0, 0));
        interp.advance_time(1025);
        assert!(!interp.next_frame_teleport());
        let ps = interp.interpolated_player_state(false).expect("ps");
        assert!((ps.origin.x - 50.0).abs() < 1e-4, "same target lerps");

        // Follow target changes from client 4 to client 9 on the other side of the map.
        interp.push_snapshot(ps_snapshot(1100, 9, 5000.0, 0));
        interp.advance_time(1075);
        assert!(interp.next_frame_teleport());
        let ps = interp.interpolated_player_state(false).expect("ps");
        assert_eq!(
            ps.origin.x, 100.0,
            "no lerp across the map before the switch"
        );
        interp.advance_time(1100);
        let ps = interp.interpolated_player_state(false).expect("ps");
        assert_eq!((ps.client_num, ps.origin.x), (9, 5000.0));
    }

    #[test]
    fn playerstate_teleport_bit_hard_cuts() {
        let mut interp = SnapshotInterpolator::new();
        interp.push_snapshot(ps_snapshot(1000, 1, 0.0, 0));
        let mut next = ps_snapshot(1050, 1, 800.0, 0);
        next.player_state.e_flags ^= EF_TELEPORT_BIT;
        interp.push_snapshot(next);
        interp.advance_time(1025);
        assert!(interp.next_frame_teleport());
        let ps = interp.interpolated_player_state(false).expect("ps");
        assert_eq!(ps.origin.x, 0.0);
    }

    #[test]
    fn servercount_flip_resets_interpolation() {
        let mut interp = SnapshotInterpolator::new();
        interp.push_snapshot(ps_snapshot(1000, 1, 0.0, 0));
        interp.push_snapshot(ps_snapshot(1050, 1, 100.0, SNAPFLAG_SERVERCOUNT));
        interp.advance_time(1025);
        assert!(interp.next_frame_teleport());
        // Neither the playerstate nor the entities blend across the restart.
        let ps = interp.interpolated_player_state(false).expect("ps");
        assert_eq!(ps.origin.x, 0.0);
        let ents = interp.interpolate_entities();
        assert_eq!(ents[0].origin.x, 0.0);

        // Once past the flip, snapshots with the same server count interpolate again.
        interp.push_snapshot(ps_snapshot(1100, 1, 200.0, SNAPFLAG_SERVERCOUNT));
        interp.advance_time(1075);
        assert!(!interp.next_frame_teleport());
        assert!((interp.interpolate_entities()[0].origin.x - 150.0).abs() < 1e-4);

        // A restart whose clock went backwards restarts the buffer instead of being dropped.
        interp.push_snapshot(ps_snapshot(500, 1, -10.0, 0));
        assert_eq!(interp.snap().map(|s| s.server_time), Some(500));
        assert!(interp.next_snap().is_none());
    }

    #[test]
    fn not_active_snapshots_are_dropped() {
        let mut interp = SnapshotInterpolator::new();
        interp.push_snapshot(ps_snapshot(1000, 1, 0.0, SNAPFLAG_NOT_ACTIVE));
        assert!(interp.snap().is_none());
        interp.push_snapshot(ps_snapshot(1050, 1, 0.0, 0));
        interp.push_snapshot(ps_snapshot(1100, 1, 0.0, SNAPFLAG_NOT_ACTIVE));
        assert_eq!(interp.snap().map(|s| s.server_time), Some(1050));
        assert!(interp.next_snap().is_none());
    }

    #[test]
    fn linear_stop_clients_lerp_between_snapshots_and_new_entities_do_not() {
        let mut interp = SnapshotInterpolator::new();
        let client = |x: f32, t: i32| EntityState {
            number: 2,
            pos: make_tr(
                TrajectoryType::LinearStop,
                t,
                50,
                Vec3::new(x, 0.0, 0.0),
                Vec3::new(1000.0, 0.0, 0.0),
            ),
            ..EntityState::default()
        };
        let mut a = ps_snapshot(1000, 0, 0.0, 0);
        a.entities = vec![client(0.0, 1000)];
        let mut b = ps_snapshot(1050, 0, 0.0, 0);
        // Server corrected the client back to x=20 in the next snapshot.
        b.entities = vec![
            client(20.0, 1050),
            EntityState {
                number: 7,
                ..EntityState::default()
            },
        ];
        interp.push_snapshot(a);
        interp.push_snapshot(b);
        interp.advance_time(1025);
        let ents = interp.interpolate_entities();
        // Lerp between eval(a, 1000) = 0 and eval(b, 1050) = 20, not extrapolation (25).
        assert!(
            (ents[0].origin.x - 10.0).abs() < 1e-4,
            "{:?}",
            ents[0].origin
        );
        // Entity 7 only exists in the next snapshot: not interpolated until it is current.
        assert_eq!(ents.len(), 1);
    }

    #[test]
    fn axis_to_angles_inverts_angles_to_axis() {
        for angles in [
            Vec3::new(20.0, -70.0, 35.0),
            Vec3::new(-45.0, 170.0, -10.0),
            Vec3::new(0.0, 90.0, 0.0),
        ] {
            let back = axis_to_angles(angles_to_axis(angles));
            assert!(
                (back - angles).abs().max_element() < 1e-3,
                "{angles:?} -> {back:?}"
            );
        }
    }

    #[test]
    fn entities_ride_their_parent_tag() {
        // A tank at (100, 0, 0) facing +Y; its turret tag sits 10 forward, 20 up, turned 30.
        let parent_origin = Vec3::new(100.0, 0.0, 0.0);
        let parent_axis = angles_to_axis(Vec3::new(0.0, 90.0, 0.0));
        let tag = (
            Vec3::new(10.0, 0.0, 20.0),
            angles_to_axis(Vec3::new(0.0, 30.0, 0.0)),
        );
        let own = Vec3::new(0.0, 15.0, 0.0);
        let attach = |tag, own_angles, player| {
            attach_to_tag(parent_origin, parent_axis, tag, own, own_angles, player)
        };

        // `density == 0`: the child's angles turn about the tag axis.
        let (origin, angles) = attach(Some(tag), false, false);
        assert!(
            (origin - Vec3::new(100.0, 10.0, 20.0)).length() < 1e-3,
            "{origin:?}"
        );
        assert!((angles - Vec3::new(0.0, 135.0, 0.0)).abs().max_element() < 1e-3);

        // `density != 0` keeps its own world angles; players keep theirs too.
        assert_eq!(attach(Some(tag), true, false).1, own);
        assert_eq!(attach(Some(tag), false, true).1, own);

        // A missing tag (`trap_R_LerpTag` fails) leaves the child on the parent origin and axis.
        let (origin, angles) = attach(None, false, false);
        assert_eq!(origin, parent_origin);
        assert!((angles.y - 105.0).abs() < 1e-3, "{angles:?}");
    }

    #[test]
    fn gravity_float_matches_bg_misc_scale_and_linear_time() {
        // #415: `BG_EvaluateTrajectory` uses `0.5 * (gravity * 0.2) * delta_time` (linear in dt),
        // and `BG_EvaluateTrajectoryDelta` uses `(gravity * 0.2) * delta_time`.
        let tr = Trajectory {
            tr_type: TrajectoryType::GravityFloat,
            tr_type_raw: TrajectoryType::GravityFloat.as_i32(),
            tr_time: 1_000,
            tr_duration: 0,
            tr_base: Vec3::new(10.0, 20.0, 100.0),
            tr_delta: Vec3::new(5.0, -2.0, 40.0),
        };
        // At dt = 2.0 s with gravity = 800:
        // pos.z = 100 + 40*2 - 0.5*(800*0.2)*2 = 100 + 80 - 160 = 20.0
        // (quadratic would have subtracted 320 instead of 160).
        let pos = bg_evaluate_trajectory_with_gravity(&tr, 3_000, DEFAULT_GRAVITY);
        assert!(
            (pos - Vec3::new(20.0, 16.0, 20.0)).length() < 1e-4,
            "{pos:?}"
        );
        // vel.z = 40 - (800*0.2)*2 = 40 - 320 = -280.0
        let vel = bg_evaluate_trajectory_delta_with_gravity(&tr, 3_000, DEFAULT_GRAVITY);
        assert!(
            (vel - Vec3::new(5.0, -2.0, -280.0)).length() < 1e-4,
            "{vel:?}"
        );
    }

    #[test]
    fn beam_endpoints_match_cg_beam_and_cg_beam_2() {
        let splines = SplinePaths::default();

        // `ET_BEAM_2` (`misc_beam`, e.g. `railgun` crane cable): start = `pos`, end = `apos`
        // (both evaluated as world positions, ignoring `origin2`).
        let beam2 = EntityState {
            number: 90,
            e_type: ET_BEAM_2,
            pos: Trajectory {
                tr_type: TrajectoryType::LinearStop,
                tr_type_raw: TrajectoryType::LinearStop.as_i32(),
                tr_time: 1_000,
                tr_duration: 2_000,
                tr_base: Vec3::new(100.0, 200.0, 50.0),
                tr_delta: Vec3::new(0.0, 0.0, 20.0),
            },
            apos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_type_raw: TrajectoryType::Stationary.as_i32(),
                tr_time: 0,
                tr_duration: 0,
                tr_base: Vec3::new(100.0, 200.0, 350.0),
                tr_delta: Vec3::ZERO,
            },
            origin2: Vec3::ZERO,
            ..EntityState::default()
        };
        let (start, end) = beam_endpoints_at(&beam2, 2_000, &splines);
        assert!((start - Vec3::new(100.0, 200.0, 70.0)).length() < 1e-4);
        assert!((end - Vec3::new(100.0, 200.0, 350.0)).length() < 1e-4);

        // `ET_BEAM` (`CG_Beam`): `pos.trBase` -> `origin2`.
        let beam = EntityState {
            number: 91,
            e_type: ET_BEAM,
            pos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_type_raw: TrajectoryType::Stationary.as_i32(),
                tr_base: Vec3::new(10.0, 20.0, 30.0),
                ..Trajectory::default()
            },
            origin2: Vec3::new(40.0, 50.0, 60.0),
            ..EntityState::default()
        };
        assert_eq!(
            beam_endpoints_at(&beam, 2_000, &splines),
            (Vec3::new(10.0, 20.0, 30.0), Vec3::new(40.0, 50.0, 60.0))
        );
    }

    #[test]
    fn sub_ms_mover_trajectories_and_wrapped_carry_stay_smooth() {
        let splines = straight_splines();
        let tank = EntityState {
            number: 60,
            e_type: ET_MOVER,
            effect2_time: 1,
            pos: make_tr(
                TrajectoryType::LinearPath,
                1_000,
                1_000,
                Vec3::ZERO,
                Vec3::ZERO,
            ),
            apos: make_tr(
                TrajectoryType::Interpolate,
                1_000,
                0,
                Vec3::new(0.0, 350.0, 0.0),
                Vec3::ZERO,
            ),
            ..EntityState::default()
        };
        let mut tank_next = tank;
        tank_next.apos.tr_base = Vec3::new(0.0, 10.0, 0.0);

        let mut interp = SnapshotInterpolator::new();
        interp.set_splines(Arc::clone(&splines));
        interp.push_snapshot(Snapshot {
            server_time: 1_000,
            message_num: 1,
            valid: true,
            entities: vec![tank],
            ..Snapshot::default()
        });
        interp.push_snapshot(Snapshot {
            server_time: 1_100,
            message_num: 2,
            valid: true,
            entities: vec![tank_next],
            ..Snapshot::default()
        });

        // At 1050.5 ms: 256 u/s along +Y => y = 0.0505 * 256 = 12.928, yaw halfway across 350->10.
        interp.advance_time_sub_ms(1_050, 0.5);
        let ents = interp.interpolate_entities();
        assert!(
            (ents[0].origin.y - 12.928).abs() < 1e-3,
            "{:?}",
            ents[0].origin
        );
        assert!(
            shortest_angle_delta(ents[0].angles.y, 0.1).abs() < 1e-2,
            "{:?}",
            ents[0].angles
        );

        // Crossing the 359 -> 1 yaw seam yields a +2 deg delta (never -358 deg).
        let (carried, delta) = carry_point_with_mover(
            Vec3::new(10.0, 0.0, 0.0),
            (Vec3::ZERO, Vec3::new(0.0, 359.0, 0.0)),
            (Vec3::new(5.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)),
        );
        assert!((delta.y - 2.0).abs() < 1e-4, "{delta:?}");
        assert!(carried.x > 14.9 && carried.y > 0.3, "{carried:?}");
    }

    #[test]
    fn extreme_trajectory_timestamps_do_not_overflow() {
        let base = Vec3::new(10.0, 20.0, 30.0);
        let delta = Vec3::new(1.0, 2.0, 3.0);
        let cases = [
            (i32::MIN, i32::MAX, 1_000),
            (i32::MAX, i32::MIN, i32::MAX),
            (-2_000_000_000, 1_500_000_000, i32::MAX),
        ];
        let types = [
            TrajectoryType::Stationary,
            TrajectoryType::Interpolate,
            TrajectoryType::GravityPaused,
            TrajectoryType::Linear,
            TrajectoryType::LinearStop,
            TrajectoryType::LinearStopBack,
            TrajectoryType::Sine,
            TrajectoryType::Gravity,
            TrajectoryType::GravityLow,
            TrajectoryType::GravityFloat,
            TrajectoryType::Accelerate,
            TrajectoryType::Decelerate,
            TrajectoryType::Spline,
            TrajectoryType::LinearPath,
        ];
        for (tr_time, at_time, tr_duration) in cases {
            for tr_type in types {
                let tr = make_tr(tr_type, tr_time, tr_duration, base, delta);
                let pos =
                    bg_evaluate_trajectory_with_gravity_sub_ms(&tr, at_time, 0.5, DEFAULT_GRAVITY);
                let vel = bg_evaluate_trajectory_delta_with_gravity(&tr, at_time, DEFAULT_GRAVITY);
                assert!(pos.is_finite(), "{tr_type:?} pos={pos:?}");
                assert!(vel.is_finite(), "{tr_type:?} vel={vel:?}");
                if matches!(
                    tr_type,
                    TrajectoryType::Stationary
                        | TrajectoryType::Interpolate
                        | TrajectoryType::GravityPaused
                ) {
                    assert_eq!(pos, base);
                    assert_eq!(vel, Vec3::ZERO);
                }
            }
        }
    }
}
