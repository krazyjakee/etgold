//! Pure-Rust id Tech 3 / W:ET entity trajectory evaluation (`BG_EvaluateTrajectory` /
//! `BG_EvaluateTrajectoryDelta`) and snapshot interpolation (`SnapshotInterpolator`).
//!
//! All coordinates and angles remain in native id Tech 3 **Z-up `f32`** Quake units and degrees.

use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::sync::Arc;

use etgold_net::{
    EntityState, PlayerState, SNAPFLAG_NOT_ACTIVE, SNAPFLAG_SERVERCOUNT, Snapshot, Trajectory,
    TrajectoryType, decode_entity_vehicle_def_id,
};
use etgold_physics::{
    CONTENTS_BODY, CONTENTS_SOLID, DynamicEntityCollider, VehicleDefId, VehicleDefRegistry,
    angle_vectors,
};
use glam::{Mat3, Vec3};
use serde::{Deserialize, Serialize};

use crate::bg_public::{
    EF_FAKEBMODEL, EF_NONSOLID_BMODEL, EF_PATH_LINK, EF_TELEPORT_BIT, ET_BEAM_2, ET_EBS_FIRETEAM,
    ET_EBS_SHOUTCAST, ET_ITEM, ET_MOVER, ET_OID_TRIGGER, ET_PLAYER, ET_TELEPORT_TRIGGER,
    ET_VEHICLE,
};
use crate::splines::SplinePaths;

mod movers;
mod remote;
mod trajectory;

pub(crate) use movers::carry_point_with_mover;
pub use movers::{
    adjust_position_for_mover_num, angles_to_axis, attach_to_tag, axis_to_angles,
    entity_transform_at,
};
use movers::{adjust_position_for_mover_num_sorted, find_entity_sorted};
pub use trajectory::{
    beam_endpoints_at, bg_evaluate_trajectory, bg_evaluate_trajectory_delta,
    bg_evaluate_trajectory_delta_with_gravity, bg_evaluate_trajectory_ex,
    bg_evaluate_trajectory_with_gravity, decode_packed_solid_bounds, encode_packed_solid_bounds,
    entity_angles_at, entity_origin_at,
};
use trajectory::{
    bg_evaluate_trajectory_ex_sub_ms, entity_angles_at_sub_ms, entity_origin_at_sub_ms,
};

/// Default id Tech 3 / W:ET ballistic gravity acceleration (`DEFAULT_GRAVITY`).
pub const DEFAULT_GRAVITY: f32 = 800.0;

/// Sentinel `entityState_t.solid` value indicating an inline BSP brush submodel (`SOLID_BMODEL`).
pub const SOLID_BMODEL: i32 = 0x00ff_ffff;

/// Maximum buffered snapshots retained by [`SnapshotInterpolator`].
pub const MAX_BUFFERED_SNAPSHOTS: usize = 32;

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

/// Oriented hull collider for a Native drivable vehicle (`ET_VEHICLE`, #86 / #87 / #168).
///
/// The packed `solid` box can only describe an axial square, so prediction rebuilds the exact
/// box the server links — the vehicle definition's hull bounds rotated by the interpolated hull
/// angles — from `modelindex` (the vehicle definition ID), without any extra wire data.
#[must_use]
pub fn vehicle_hull_collider(ent: &InterpolatedEntity) -> Option<DynamicEntityCollider> {
    vehicle_hull_collider_with_registry(ent, crate::vehicles::builtin_vehicle_registry())
}

/// Oriented hull collider for any data-driven `ET_VEHICLE` looked up in `registry` (#168).
#[must_use]
pub fn vehicle_hull_collider_with_registry(
    ent: &InterpolatedEntity,
    registry: &VehicleDefRegistry,
) -> Option<DynamicEntityCollider> {
    if ent.e_type != ET_VEHICLE || !(ent.origin.is_finite() && ent.angles.is_finite()) {
        return None;
    }
    let def_id = decode_entity_vehicle_def_id(&ent.state)?;
    let spec = registry.get_spec(VehicleDefId(def_id))?;
    Some(DynamicEntityCollider::OrientedBox {
        entity_num: ent.number,
        origin: ent.origin,
        angles_deg: ent.angles,
        mins: spec.hull_mins,
        maxs: spec.hull_maxs,
        contents: CONTENTS_SOLID,
    })
}

/// Oriented solid box of a Native `.egw` objective collider: `ET_GENERAL` + `EF_FAKEBMODEL`
/// marked with [`etgold_net::NATIVE_ORIENTED_BOX_DENSITY`], box `origin2..angles2` rotated by
/// the entity yaw — exactly the box the server links.
#[must_use]
pub fn native_oriented_box_collider(ent: &InterpolatedEntity) -> Option<DynamicEntityCollider> {
    let s = &ent.state;
    if s.e_type != 0
        || s.e_flags & EF_FAKEBMODEL == 0
        || s.density != etgold_net::NATIVE_ORIENTED_BOX_DENSITY
        || s.solid == 0
    {
        return None;
    }
    let (mins, maxs) = (s.origin2, s.angles2);
    if !(ent.origin.is_finite() && ent.angles.is_finite() && mins.is_finite() && maxs.is_finite())
        || mins.cmpgt(maxs).any()
    {
        return None;
    }
    Some(DynamicEntityCollider::OrientedBox {
        entity_num: ent.number,
        origin: ent.origin,
        angles_deg: Vec3::new(0.0, ent.angles.y, 0.0),
        mins,
        maxs,
        contents: CONTENTS_SOLID,
    })
}

/// Highest regular entity number (`ENTITYNUM_MAX_NORMAL = MAX_GENTITIES - 2`).
pub const ENTITYNUM_MAX_NORMAL: i32 = 1022;

/// Look up an entity by `number` using `binary_search_by_key` on snapshot-sorted slices, with a
/// linear fallback only when `sorted` is `false`.
#[inline]
pub(crate) fn find_entity_by_num_sorted(
    entities: &[EntityState],
    number: i32,
    sorted: bool,
) -> Option<&EntityState> {
    find_entity_sorted(entities, number, sorted)
}

/// Look up an entity by `number` using `binary_search_by_key` on snapshot-sorted slices, with a
/// linear fallback if a synthetic caller passed an unsorted slice.
#[inline]
pub(crate) fn find_entity_by_num(entities: &[EntityState], number: i32) -> Option<&EntityState> {
    find_entity_sorted(entities, number, false)
}

/// Look up an interpolated entity by `number` using `binary_search_by_key` on snapshot-sorted
/// slices, skipping the linear fallback on miss when `sorted` is `true`.
#[inline]
pub(crate) fn find_interpolated_by_num_sorted(
    entities: &[InterpolatedEntity],
    number: i32,
    sorted: bool,
) -> Option<&InterpolatedEntity> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) if sorted => None,
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

/// Look up an interpolated entity by `number` using `binary_search_by_key` on snapshot-sorted
/// slices, with a linear fallback if a synthetic caller passed an unsorted slice.
#[inline]
pub(crate) fn find_interpolated_by_num(
    entities: &[InterpolatedEntity],
    number: i32,
) -> Option<&InterpolatedEntity> {
    find_interpolated_by_num_sorted(entities, number, false)
}

/// Classic client entity slots (`MAX_CLIENTS`): get `TR_LINEAR_STOP` snapshot lerp.
const MAX_CLIENT_ENTITIES: i32 = 64;
/// ETGold Native client entity slots (`MAX_CLIENTS_NATIVE`): `ET_PLAYER` slots `64..128` also get
/// `TR_LINEAR_STOP` snapshot lerp without affecting Classic non-player entities at `64..128`.
const MAX_NATIVE_CLIENT_ENTITIES: i32 = 128;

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

pub use etgold_physics::bg_rules::{angle_normalize_360 as normalize_angle_360, lerp_angle};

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

/// Snapshot paired with a one-time `entities` sortedness check computed on ingestion.
#[derive(Debug, Clone)]
struct BufferedSnapshot {
    snap: Arc<Snapshot>,
    sorted: bool,
}

impl BufferedSnapshot {
    #[inline]
    fn new(snap: Arc<Snapshot>) -> Self {
        let sorted = snap.entities.windows(2).all(|w| w[0].number < w[1].number);
        Self { snap, sorted }
    }
}

/// Manages the active `(snap, next_snap)` interpolation window, computes `cg_time` and
/// `frame_interpolation` (`0.0..=1.0`), and evaluates all entity & inline brush mover poses.
#[derive(Debug, Clone)]
pub struct SnapshotInterpolator {
    snap: Option<BufferedSnapshot>,
    next_snap: Option<BufferedSnapshot>,
    queue: VecDeque<BufferedSnapshot>,
    cg_time: i32,
    cg_time_sub_ms: f32,
    frame_interpolation: f32,
    this_frame_teleport: bool,
    skipped_snaps: Vec<Arc<Snapshot>>,
    splines: Arc<SplinePaths>,
    vehicle_defs: Arc<VehicleDefRegistry>,
    /// Per-entity received-state tracks smoothing sparsely updated Native players and vehicles.
    remote: remote::RemoteMotionTracks,
}

impl Default for SnapshotInterpolator {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotInterpolator {
    /// Create an empty [`SnapshotInterpolator`].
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
            splines: Arc::default(),
            vehicle_defs: Arc::clone(crate::vehicles::builtin_vehicle_registry()),
            remote: remote::RemoteMotionTracks::default(),
        }
    }

    /// Install the current map's spline paths (kept across [`Self::reset`]) used for
    /// `TR_SPLINE` / `TR_LINEAR_PATH` entities.
    pub fn set_splines(&mut self, splines: Arc<SplinePaths>) {
        self.splines = splines;
    }

    /// Install the active data-driven [`VehicleDefRegistry`] (kept across [`Self::reset`]) used
    /// to resolve oriented hull bounds for custom `ET_VEHICLE` entities (#168).
    pub fn set_vehicle_defs(&mut self, vehicle_defs: Arc<VehicleDefRegistry>) {
        self.vehicle_defs = vehicle_defs;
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
        self.remote.clear();
    }

    /// Current client interpolation timestamp (`cg.time`, server milliseconds).
    #[must_use]
    pub const fn cg_time(&self) -> i32 {
        self.cg_time
    }

    /// Borrow the active base snapshot (`cg.snap`).
    #[must_use]
    pub fn snap(&self) -> Option<&Snapshot> {
        self.snap.as_ref().map(|b| &*b.snap)
    }

    /// Borrow the active base snapshot as a shared [`Arc`] (`cg.snap`).
    #[must_use]
    pub fn snap_arc(&self) -> Option<&Arc<Snapshot>> {
        self.snap.as_ref().map(|b| &b.snap)
    }

    /// Borrow the active target snapshot (`cg.nextSnap`), if buffered.
    #[must_use]
    pub fn next_snap(&self) -> Option<&Snapshot> {
        self.next_snap.as_ref().map(|b| &*b.snap)
    }

    /// Whether the active base snapshot's `entities` slice (and therefore the latest
    /// [`Self::interpolate_entities_into`] output) is strictly sorted by ascending entity number.
    #[must_use]
    pub(crate) fn snap_entities_sorted(&self) -> bool {
        self.snap.as_ref().is_none_or(|b| b.sorted)
    }

    /// Whether the active target snapshot's `entities` slice is strictly sorted by ascending
    /// entity number.
    #[must_use]
    pub(crate) fn next_snap_entities_sorted(&self) -> bool {
        self.next_snap.as_ref().is_none_or(|b| b.sorted)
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
    pub fn take_skipped_snaps(&mut self) -> Vec<Arc<Snapshot>> {
        std::mem::take(&mut self.skipped_snaps)
    }

    /// `cg.nextFrameTeleport`: the playerstate must hard-cut from `snap` to `next_snap`
    /// (see [`is_snapshot_teleport`]). `false` without a `next_snap`.
    #[must_use]
    pub fn next_frame_teleport(&self) -> bool {
        match (&self.snap, &self.next_snap) {
            (Some(a), Some(b)) => is_snapshot_teleport(&a.snap, &b.snap),
            _ => false,
        }
    }

    /// Blend `snap.ps` toward `next_snap.ps` at the current `cg_time`
    /// (`CG_InterpolatePlayerState`); `None` before the first snapshot. Returns the snapshot
    /// playerstate unchanged across a [`Self::next_frame_teleport`] or without a `next_snap`.
    #[cfg(test)]
    #[must_use]
    pub fn interpolated_player_state(&self, grab_angles: bool) -> Option<PlayerState> {
        let prev = &self.snap.as_ref()?.snap;
        match &self.next_snap {
            Some(next)
                if next.snap.server_time > prev.server_time
                    && !is_snapshot_teleport(prev, &next.snap) =>
            {
                let frac = (((i64::from(self.cg_time) - i64::from(prev.server_time)) as f32
                    + self.cg_time_sub_ms)
                    / (i64::from(next.snap.server_time) - i64::from(prev.server_time)) as f32)
                    .clamp(0.0, 1.0);
                Some(interpolate_player_state(
                    &prev.player_state,
                    &next.snap.player_state,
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
    pub fn push_snapshot(&mut self, snap: impl Into<Arc<Snapshot>>) {
        let snap = snap.into();
        if !snap.valid || snap.snap_flags & SNAPFLAG_NOT_ACTIVE != 0 {
            return;
        }

        if let Some(latest) = self
            .queue
            .back()
            .or(self.next_snap.as_ref())
            .or(self.snap.as_ref())
            && server_count_changed(&latest.snap, &snap)
        {
            // A server restart invalidates every entity's received-state history.
            self.remote.restart();
            if snap.server_time <= latest.snap.server_time {
                self.snap = None;
                self.next_snap = None;
                self.queue.clear();
            }
        }
        self.remote.ingest(
            &snap,
            f64::from(self.cg_time) + f64::from(self.cg_time_sub_ms),
        );

        if self.snap.is_none() {
            self.cg_time = snap.server_time;
            self.snap = Some(BufferedSnapshot::new(snap));
            self.frame_interpolation = 0.0;
            return;
        }

        if self.next_snap.is_none() {
            let cur_time = self.snap.as_ref().map_or(i32::MIN, |s| s.snap.server_time);
            if snap.server_time > cur_time {
                self.next_snap = Some(BufferedSnapshot::new(snap));
            } else if snap.server_time == cur_time {
                self.snap = Some(BufferedSnapshot::new(snap));
            }
            return;
        }

        let latest_time = self
            .queue
            .back()
            .or(self.next_snap.as_ref())
            .map_or(i32::MIN, |s| s.snap.server_time);

        if snap.server_time <= latest_time {
            return;
        }

        if self.queue.len() >= MAX_BUFFERED_SNAPSHOTS {
            self.queue.pop_front();
        }
        self.queue.push_back(BufferedSnapshot::new(snap));
    }

    /// Advance `cg_time` to `target_cg_time`, rolling `(snap, next_snap)` forward through queued
    /// snapshots and recomputing `frame_interpolation` in `0.0..=1.0`.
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
        while let Some(next_time) = self.next_snap.as_ref().map(|s| s.snap.server_time) {
            if self.cg_time >= next_time {
                if let Some(promoted) = self.next_snap.take() {
                    if let Some(prev) = self.snap.replace(promoted) {
                        if let Some(cur) = self.snap.as_ref()
                            && is_snapshot_teleport(&prev.snap, &cur.snap)
                        {
                            self.this_frame_teleport = true;
                        }
                        if promoted_any {
                            self.skipped_snaps.push(prev.snap);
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
                let span = i64::from(s1.snap.server_time) - i64::from(s0.snap.server_time);
                if span > 0 {
                    let frac = ((i64::from(self.cg_time) - i64::from(s0.snap.server_time)) as f32
                        + sub)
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
    #[cfg(test)]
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
        let Some(snap_buf) = &self.snap else {
            return;
        };
        let snap = &snap_buf.snap;
        let snap_sorted = snap_buf.sorted;

        let (next_entities, next_sorted) = self
            .next_snap
            .as_ref()
            .map_or((&[][..], true), |ns| (ns.snap.entities.as_slice(), ns.sorted));

        let snap_dt_sec = self
            .next_snap
            .as_ref()
            .map(|ns| {
                ((i64::from(ns.snap.server_time) - i64::from(snap.server_time)) as f32 * 0.001)
                    .max(0.001)
            })
            .unwrap_or(0.05);

        let frac = self.frame_interpolation;
        let cg_time = self.cg_time;
        let cg_sub_ms = self.cg_time_sub_ms;
        let next_time = self
            .next_snap
            .as_ref()
            .map_or(snap.server_time, |ns| ns.snap.server_time);
        // A server restart invalidates every entity's history: hard-cut everything.
        let restarted = self
            .next_snap
            .as_ref()
            .is_some_and(|ns| server_count_changed(snap, &ns.snap));
        // Native servers update distant players and vehicles at a reduced, irregular rate and
        // carry them forward unchanged in between: their per-entity received-state tracks replace
        // the snapshot-pair lerp (#184). Inactive on stock servers.
        let remote_tracks = self.remote.enabled() && !restarted;
        let render_ms = f64::from(cg_time) + f64::from(cg_sub_ms);

        // Network snapshots are always sorted by ascending `number` (checked once on
        // `push_snapshot`), enabling an O(N) zero-allocation two-pointer merge and O(log N)
        // miss-fast `find_entity_sorted` lookups; fall back to linear lookup only if a synthetic
        // caller supplied unsorted entities.
        let use_two_pointer = !restarted && !next_entities.is_empty() && snap_sorted && next_sorted;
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
                        && ((0..MAX_CLIENT_ENTITIES).contains(&ent.number)
                            || ((MAX_CLIENT_ENTITIES..MAX_NATIVE_CLIENT_ENTITIES)
                                .contains(&ent.number)
                                && ent.e_type == ET_PLAYER))));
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
                    DEFAULT_GRAVITY,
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
                    bg_evaluate_trajectory_delta_with_gravity(&ent.pos, cg_time, DEFAULT_GRAVITY),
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

            let mut state = *ent;
            if ent.e_type == ET_VEHICLE
                && lerp_pos
                && let Some(next) = next_ent
                && ent.pos.tr_delta.is_finite()
                && next.pos.tr_delta.is_finite()
            {
                state.pos.tr_delta = ent.pos.tr_delta.lerp(next.pos.tr_delta, frac);
            }
            let (mut origin, mut velocity, mut angles) = (origin, velocity, angles);
            if remote_tracks
                && !teleported
                && linked.is_none()
                && (ent.e_type == ET_PLAYER || ent.e_type == ET_VEHICLE)
                && ent.number != snap.player_state.client_num
                && let Some(pose) = self.remote.pose(ent.number, render_ms)
            {
                origin = pose.origin;
                velocity = pose.velocity;
                angles = pose.angles;
                if ent.e_type == ET_VEHICLE {
                    // Turret, steering, top MG and physical velocity follow the hull's timeline
                    // (wheel spin is an accumulated phase and stays on the snapshot value).
                    state.pos.tr_delta = pose.physical_velocity;
                    state.angles = pose.turret;
                    state.angles2.x = pose.top_mg_pitch_yaw.0;
                    state.angles2.y = pose.top_mg_pitch_yaw.1;
                }
            }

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
                state,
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
    /// re-evaluated at the snapshot time by prediction. Native vehicles use their oriented hull
    /// ([`vehicle_hull_collider`]), matching the server's linked hull.
    ///
    /// Skips the local player's own entity (`local_client_num`) and everything
    /// `CG_BuildSolidList` keeps out of `cg_solidEntities` ([`is_prediction_solid`]).
    #[cfg(test)]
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
            if let Some(hull) = vehicle_hull_collider_with_registry(ent, &self.vehicle_defs) {
                out.push(hull);
            } else if let Some(model_idx) = ent.inline_model_index {
                out.push(DynamicEntityCollider::InlineModel {
                    entity_num: ent.number,
                    model_idx,
                    origin: ent.origin,
                    angles_deg: ent.angles,
                });
            } else if let Some(obb) = native_oriented_box_collider(ent) {
                out.push(obb);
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

#[cfg(test)]
mod tests;
