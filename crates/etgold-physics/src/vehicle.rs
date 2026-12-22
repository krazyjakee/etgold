//! Deterministic multi-crew drivable vehicle simulation (`bg_vmove`).
//!
//! Runs in native id Tech 3 **right-handed Z-up `f32`** Quake units against [`CollisionWorld`] at
//! the fixed Native step (`pmove_msec = 8`) so server authority and client prediction stay
//! bit-identical without touching [`crate::pmove`] (`bg_pmove`).
//!
//! Initial Native-only archetypes:
//! - [`VehicleType::Tank`]: 2 seats — Driver/Main Gunner (seat 0, enclosed) + Top-Mounted MG
//!   Gunner (seat 1, exposed on the turret roof).
//! - [`VehicleType::TransportTruck`]: 7 seats — Driver (seat 0) + 6 passengers seated in the open
//!   rear cargo bed (seats 1..=6, exposed, able to look around and fire personal weapons).
//!
//! Hull collision: every hull is an oriented box ([`VehicleSpec::hull_mins`] /
//! [`VehicleSpec::hull_maxs`] rotated by the hull angles, see [`trace_oriented_box`]) for players
//! and other vehicles, while [`vmove`] drives a raycast-suspension chassis (`chassis` module).

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::clipmap::angle_vectors;
use crate::collision_world::CollisionWorld;

mod chassis;
pub mod definition;
mod exit;
mod oriented_box;
mod specs;

pub use definition::{
    BUILTIN_TANK_VEHICLE_TOML, BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML, DynamicSeatSpec,
    DynamicVehicleSpec, DynamicVehicleWeaponSpec, MAX_CUSTOM_VEHICLE_WEAPONS,
    MAX_HULL_COLLISION_BOXES, MAX_SUSPENSION_PROBES, MAX_VEHICLE_DEF_BYTES, MAX_VEHICLE_DEFS,
    MAX_VEHICLE_DISPLAY_NAME_LEN, MAX_VEHICLE_HEALTH, MAX_VEHICLE_NAME_LEN, MAX_VEHICLE_NODE_NAMES,
    MAX_VEHICLE_TAG_LEN, MAX_VEHICLE_VFS_PATH_LEN, MIN_SUSPENSION_PROBES,
    VEHICLE_DEF_SCHEMA_VERSION, VehicleAudioDef, VehicleAudioProfile, VehicleBuoyancyDef,
    VehicleClass, VehicleCustomWeaponDef, VehicleDamageMultipliers, VehicleDefError, VehicleDefId,
    VehicleDefRegistry, VehicleDefinition, VehicleEffectsDef, VehicleHandlingDef, VehicleHealthDef,
    VehicleHullBox, VehicleHullDef, VehicleMainCannonDef, VehicleRenderDef, VehicleSeatDef,
    VehicleSuspensionDef, VehicleTopMgDef, VehicleWeaponFireMode, VehicleWeaponsDef,
    canonical_vehicle_def_hash, format_vehicle_def_hash, normalize_vehicle_name, to_vehicle_spec,
    validate_vehicle_name, validate_vfs_path, vehicle_seat_weapon_muzzle_with_spec,
};
pub use exit::{
    find_clear_exit_origin, find_clear_exit_origin_with_spec, vehicle_roof_exit_origin,
    vehicle_roof_exit_origin_with_spec,
};
pub use oriented_box::{
    OrientedBox, is_oriented_hull_entity, mark_oriented_hull_entity, point_in_oriented_box,
    trace_oriented_box,
};
pub use specs::*;

/// Maximum seats supported by any ETGold Native vehicle archetype (packed into 8-slot wire maps).
pub const MAX_VEHICLE_SEATS: usize = 8;

/// Default fixed simulation sub-step in milliseconds (`pmove_msec = 8`, 125 Hz).
pub const DEFAULT_VMOVE_MSEC: i32 = 8;

/// Maximum simulation sub-steps processed in a single [`vmove`] call to bound stall catch-up.
const MAX_VMOVE_STEPS_PER_CMD: i32 = 32;

/// Distance (Quake units) behind the vehicle in third-person chase camera mode.
pub const VEHICLE_CHASE_CAM_BACK_DIST: f32 = 310.0;

/// Vertical elevation offset (Quake units) above the vehicle origin in third-person chase mode,
/// clearing the original Churchill turret roof and top-mounted MG nest.
pub const VEHICLE_CHASE_CAM_UP_OFFSET: f32 = 142.0;

/// Minimum orbit pitch (degrees, negative = looking upward) for the third-person chase arm so it
/// never dives into the ground behind the hull when aiming upward.
pub const VEHICLE_CHASE_CAM_PITCH_MIN_DEG: f32 = -14.0;

/// Maximum orbit pitch (degrees, positive = looking downward) for the third-person chase arm.
pub const VEHICLE_CHASE_CAM_PITCH_MAX_DEG: f32 = 24.0;

/// Half-extent (Quake units) of the collision trace box used to pull the chase camera in front of
/// solid world geometry.
pub const VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT: f32 = 6.0;

/// Unit forward vector of the third-person chase arm for `view_angles_deg` (`[pitch, yaw, roll]`),
/// shared by client camera placement (`etgold-cgame`) and server visibility culling
/// (`etgold-server`).
#[must_use]
pub fn vehicle_chase_arm_direction(view_angles_deg: Vec3) -> Vec3 {
    let pitch = if view_angles_deg.x.is_finite() {
        view_angles_deg.x.clamp(
            VEHICLE_CHASE_CAM_PITCH_MIN_DEG,
            VEHICLE_CHASE_CAM_PITCH_MAX_DEG,
        )
    } else {
        0.0
    };
    let yaw = if view_angles_deg.y.is_finite() {
        view_angles_deg.y
    } else {
        0.0
    };
    let (fwd, _, _) = angle_vectors(Vec3::new(pitch, yaw, 0.0));
    fwd
}

/// Deterministic vehicle kinematic state stepped by [`vmove`] on both server and client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VehicleMoveState {
    /// Archetype driving handling, dimensions, and turret limits.
    pub vehicle_type: VehicleType,
    /// Last simulated timestamp in server milliseconds.
    pub command_time: i32,
    /// Hull origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Hull linear velocity in native Z-up Quake units/sec.
    pub velocity: Vec3,
    /// Hull Euler angles `[pitch, yaw, roll]` in degrees (id Tech 3 convention).
    pub hull_angles: Vec3,
    /// Main turret world yaw in degrees (Tank).
    pub turret_yaw: f32,
    /// Main cannon elevation pitch in id Tech 3 degrees (negative = up; Tank).
    pub turret_pitch: f32,
    /// Top-mounted MG world yaw in degrees (Tank).
    pub top_mg_yaw: f32,
    /// Top-mounted MG pitch in id Tech 3 degrees (negative = up; Tank).
    pub top_mg_pitch: f32,
    /// Accumulated wheel/tread rotation phase in degrees.
    pub wheel_spin_deg: f32,
    /// Steering angle in degrees (virtual for tracks and rudders), used for yaw and rendering.
    pub steer_angle_deg: f32,
    /// `true` when at least one suspension probe is in contact (output of [`vmove`]; never read
    /// back, so snapshots need not carry it).
    pub grounded: bool,
    /// Mean contact surface normal under the wheels (output of [`vmove`], `+Z` when airborne).
    pub ground_normal: Vec3,
    /// `true` once hull health reaches `0` (coasts to a stop as a wreck).
    pub destroyed: bool,
}

impl VehicleMoveState {
    /// Construct a fresh stationary vehicle at `origin` facing `yaw_deg`.
    #[must_use]
    pub fn spawn(vehicle_type: VehicleType, origin: Vec3, yaw_deg: f32, command_time: i32) -> Self {
        let yaw = normalize_deg_360(yaw_deg);
        Self {
            vehicle_type,
            command_time,
            origin,
            velocity: Vec3::ZERO,
            hull_angles: Vec3::new(0.0, yaw, 0.0),
            turret_yaw: yaw,
            turret_pitch: 0.0,
            top_mg_yaw: yaw,
            top_mg_pitch: 0.0,
            wheel_spin_deg: 0.0,
            steer_angle_deg: 0.0,
            grounded: false,
            ground_normal: Vec3::Z,
            destroyed: false,
        }
    }

    /// Return the static [`VehicleSpec`] for this state.
    #[must_use]
    pub const fn spec(&self) -> &'static VehicleSpec {
        vehicle_spec(self.vehicle_type)
    }

    /// Signed forward speed along the hull's horizontal forward axis (Quake units/sec).
    #[must_use]
    pub fn forward_speed(&self) -> f32 {
        let (fwd, _, _) = angle_vectors(Vec3::new(0.0, self.hull_angles.y, 0.0));
        self.velocity.dot(fwd)
    }
}

/// Per-command driver and gunner inputs consumed by [`vmove`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VehicleMoveInput {
    /// Target timestamp in server milliseconds (`usercmd_t.serverTime`).
    pub server_time: i32,
    /// Forward/reverse throttle (`-127..=127`).
    pub forward_move: i8,
    /// Steering input (`-127..=127`; positive = steer right, negative = steer left).
    pub right_move: i8,
    /// Handbrake input (`< 0` or `> 0` engages braking on some bindings; `< 0` = brake).
    pub up_move: i8,
    /// Driver desired aim `[pitch, yaw, roll]` in degrees (drives main turret on Tank).
    pub driver_aim_angles: Vec3,
    /// `true` when seat 0 (driver) is occupied.
    pub has_driver: bool,
    /// Optional top-gunner desired aim `[pitch, yaw, roll]` in degrees (Tank seat 1).
    pub top_gunner_aim_angles: Option<Vec3>,
}

/// Configuration for [`vmove`], pinned to Native `pmove_msec = 8` by default.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VmoveConfig {
    /// Fixed sub-step duration in milliseconds (`8` = 125 Hz, matching Native `pmove_fixed 1`).
    pub pmove_msec: i32,
    /// Downward gravity acceleration in Quake units/sec² (`800.0`).
    pub gravity: f32,
}

impl Default for VmoveConfig {
    fn default() -> Self {
        Self {
            pmove_msec: DEFAULT_VMOVE_MSEC,
            gravity: 800.0,
        }
    }
}

/// World-space seat pose returned by [`vehicle_seat_world_transform`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeatWorldPose {
    /// World Z-up seat anchor position (used for seated player origin / hitbox).
    pub origin: Vec3,
    /// World Z-up first-person camera eye position.
    pub eye_origin: Vec3,
    /// World orientation `[pitch, yaw, roll]` degrees for the seat base.
    pub angles_deg: Vec3,
}

/// Normalize an angle in degrees to `[0.0, 360.0)`.
#[must_use]
pub fn normalize_deg_360(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let m = deg % 360.0;
    if m < 0.0 { m + 360.0 } else { m }
}

/// Shortest signed angular difference `target - current` in `(-180.0, 180.0]`.
#[must_use]
pub fn shortest_deg_delta(current: f32, target: f32) -> f32 {
    let mut d = (target - current) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    } else if d <= -180.0 {
        d += 360.0;
    }
    d
}

/// Move `current` toward `target` by at most `max_step_deg` along the shortest angular arc.
#[must_use]
pub fn approach_angle_deg(current: f32, target: f32, max_step_deg: f32) -> f32 {
    let delta = shortest_deg_delta(current, target);
    let step = delta.clamp(-max_step_deg.abs(), max_step_deg.abs());
    normalize_deg_360(current + step)
}

/// Transform a local point `(forward, left, up)` in vehicle hull space into world Z-up space.
#[must_use]
pub fn vehicle_local_to_world(hull_origin: Vec3, hull_angles_deg: Vec3, local: Vec3) -> Vec3 {
    let (forward, right, up) = angle_vectors(hull_angles_deg);
    let left = -right;
    hull_origin + forward * local.x + left * local.y + up * local.z
}

/// Compute a conservative world-space AABB `(mins, maxs)` enclosing a rotated vehicle hull.
#[must_use]
pub fn vehicle_world_bounds(state: &VehicleMoveState) -> (Vec3, Vec3) {
    let spec = state.spec();
    vehicle_world_bounds_for_hull(state, spec.hull_mins, spec.hull_maxs)
}

/// Compute a conservative world-space AABB `(mins, maxs)` enclosing a rotated vehicle hull using
/// any data-driven [`DynamicVehicleSpec`].
#[must_use]
pub fn vehicle_world_bounds_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
) -> (Vec3, Vec3) {
    vehicle_world_bounds_for_hull(state, spec.hull_mins, spec.hull_maxs)
}

fn vehicle_world_bounds_for_hull(
    state: &VehicleMoveState,
    hull_mins: Vec3,
    hull_maxs: Vec3,
) -> (Vec3, Vec3) {
    let (forward, right, up) = angle_vectors(state.hull_angles);
    let left = -right;
    let corners = [
        Vec3::new(hull_mins.x, hull_mins.y, hull_mins.z),
        Vec3::new(hull_maxs.x, hull_mins.y, hull_mins.z),
        Vec3::new(hull_mins.x, hull_maxs.y, hull_mins.z),
        Vec3::new(hull_maxs.x, hull_maxs.y, hull_mins.z),
        Vec3::new(hull_mins.x, hull_mins.y, hull_maxs.z),
        Vec3::new(hull_maxs.x, hull_mins.y, hull_maxs.z),
        Vec3::new(hull_mins.x, hull_maxs.y, hull_maxs.z),
        Vec3::new(hull_maxs.x, hull_maxs.y, hull_maxs.z),
    ];
    let mut mins = Vec3::splat(f32::INFINITY);
    let mut maxs = Vec3::splat(f32::NEG_INFINITY);
    for c in corners {
        let w = state.origin + forward * c.x + left * c.y + up * c.z;
        mins = mins.min(w);
        maxs = maxs.max(w);
    }
    (mins, maxs)
}

/// Compute the world Z-up seat anchor, eye position, and base angles for `seat_index`.
#[must_use]
pub fn vehicle_seat_world_transform(
    state: &VehicleMoveState,
    seat_index: u8,
) -> Option<SeatWorldPose> {
    let spec = state.spec();
    let seat = spec.seats.get(usize::from(seat_index))?;
    Some(seat_world_transform_inner(
        state,
        spec.turret_pivot_local,
        seat.local_offset,
        seat.eye_offset,
        seat.attached_to_turret,
        seat.role,
    ))
}

/// Compute the world Z-up seat anchor, eye position, and base angles for `seat_index` using any
/// data-driven [`DynamicVehicleSpec`].
#[must_use]
pub fn vehicle_seat_world_transform_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
    seat_index: u8,
) -> Option<SeatWorldPose> {
    let seat = spec.seats.get(usize::from(seat_index))?;
    Some(seat_world_transform_inner(
        state,
        spec.turret_pivot_local,
        seat.local_offset,
        seat.eye_offset,
        seat.attached_to_turret,
        seat.role,
    ))
}

fn seat_world_transform_inner(
    state: &VehicleMoveState,
    turret_pivot_local: Vec3,
    local_offset: Vec3,
    eye_offset: Vec3,
    attached_to_turret: bool,
    role: SeatRole,
) -> SeatWorldPose {
    if attached_to_turret {
        // Rotate seat offset relative to turret pivot by turret yaw while keeping hull pitch/roll.
        let pivot_world =
            vehicle_local_to_world(state.origin, state.hull_angles, turret_pivot_local);
        let rel = local_offset - turret_pivot_local;
        let turret_angles = Vec3::new(state.hull_angles.x, state.turret_yaw, state.hull_angles.z);
        let origin = vehicle_local_to_world(pivot_world, turret_angles, rel);
        let eye_origin = vehicle_local_to_world(origin, turret_angles, eye_offset);
        let aim_angles = match role {
            SeatRole::Gunner => Vec3::new(state.top_mg_pitch, state.top_mg_yaw, 0.0),
            _ => Vec3::new(state.turret_pitch, state.turret_yaw, 0.0),
        };
        SeatWorldPose {
            origin,
            eye_origin,
            angles_deg: aim_angles,
        }
    } else {
        let origin = vehicle_local_to_world(state.origin, state.hull_angles, local_offset);
        let eye_origin =
            vehicle_local_to_world(state.origin, state.hull_angles, local_offset + eye_offset);
        let base_angles = match role {
            SeatRole::DriverGunner => Vec3::new(state.turret_pitch, state.turret_yaw, 0.0),
            SeatRole::Gunner => Vec3::new(state.top_mg_pitch, state.top_mg_yaw, 0.0),
            _ => state.hull_angles,
        };
        SeatWorldPose {
            origin,
            eye_origin,
            angles_deg: base_angles,
        }
    }
}

/// Compute the world Z-up muzzle origin and forward unit direction for the tank's main cannon.
#[must_use]
pub fn tank_cannon_muzzle(state: &VehicleMoveState) -> Option<(Vec3, Vec3)> {
    let spec = state.spec();
    cannon_muzzle_inner(
        state,
        spec.main_cannon_damage,
        spec.turret_pivot_local,
        spec.cannon_muzzle_offset,
    )
}

/// Compute the world Z-up muzzle origin and forward unit direction for any data-driven vehicle's
/// main cannon.
#[must_use]
pub fn vehicle_cannon_muzzle_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
) -> Option<(Vec3, Vec3)> {
    cannon_muzzle_inner(
        state,
        spec.main_cannon_damage,
        spec.turret_pivot_local,
        spec.cannon_muzzle_offset,
    )
}

fn cannon_muzzle_inner(
    state: &VehicleMoveState,
    main_cannon_damage: i32,
    turret_pivot_local: Vec3,
    cannon_muzzle_offset: Vec3,
) -> Option<(Vec3, Vec3)> {
    if main_cannon_damage <= 0 {
        return None;
    }
    let pivot = vehicle_local_to_world(state.origin, state.hull_angles, turret_pivot_local);
    let aim_angles = Vec3::new(state.turret_pitch, state.turret_yaw, 0.0);
    let (fwd, right, up) = angle_vectors(aim_angles);
    let left = -right;
    let muzzle = pivot
        + fwd * cannon_muzzle_offset.x
        + left * cannon_muzzle_offset.y
        + up * cannon_muzzle_offset.z;
    Some((muzzle, fwd.normalize_or_zero()))
}

/// Compute the world Z-up muzzle origin and forward unit direction for the tank's top-mounted MG.
#[must_use]
pub fn tank_top_mg_muzzle(state: &VehicleMoveState) -> Option<(Vec3, Vec3)> {
    let spec = state.spec();
    top_mg_muzzle_inner(
        state,
        spec.top_mg_damage,
        spec.turret_slew_deg_per_sec > 0.0,
        spec.turret_pivot_local,
        spec.top_mg_pivot_offset,
    )
}

/// Compute the world Z-up muzzle origin and forward unit direction for any data-driven vehicle's
/// mounted MG.
#[must_use]
pub fn vehicle_top_mg_muzzle_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
) -> Option<(Vec3, Vec3)> {
    top_mg_muzzle_inner(
        state,
        spec.top_mg_damage,
        spec.top_mg_attached_to_turret(),
        spec.turret_pivot_local,
        spec.top_mg_pivot_offset,
    )
}

fn top_mg_muzzle_inner(
    state: &VehicleMoveState,
    top_mg_damage: i32,
    has_turret: bool,
    turret_pivot_local: Vec3,
    top_mg_pivot_offset: Vec3,
) -> Option<(Vec3, Vec3)> {
    if top_mg_damage <= 0 {
        return None;
    }
    let mg_pivot = if has_turret {
        let pivot_world =
            vehicle_local_to_world(state.origin, state.hull_angles, turret_pivot_local);
        let turret_angles = Vec3::new(state.hull_angles.x, state.turret_yaw, state.hull_angles.z);
        vehicle_local_to_world(pivot_world, turret_angles, top_mg_pivot_offset)
    } else {
        vehicle_local_to_world(state.origin, state.hull_angles, top_mg_pivot_offset)
    };
    let (fwd, _, _) = angle_vectors(Vec3::new(state.top_mg_pitch, state.top_mg_yaw, 0.0));
    let dir = fwd.normalize_or_zero();
    Some((mg_pivot + dir * 28.0, dir))
}

/// Step deterministic vehicle physics (`bg_vmove`) from `state.command_time` to `input.server_time`
/// using fixed `cfg.pmove_msec` (8 ms) sub-steps against `world`.
///
/// Each sub-step runs the raycast-suspension chassis (per-wheel spring probes, traction-limited
/// drivetrain, contact-plane pitch / roll, compound chassis sweep with step-up). The result only
/// depends on the networked kinematics (`origin`, `velocity`, `hull_angles`, `steer_angle_deg`,
/// `destroyed`, articulation) — `grounded` / `ground_normal` are outputs — so server authority and
/// client prediction replaying from a snapshot stay bit-identical.
pub fn vmove(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
    cfg: &VmoveConfig,
) {
    let spec = state.spec().as_chassis_ref();
    vmove_inner(state, input, &spec, world, pass_entity_num, cfg);
}

/// Step deterministic vehicle physics (`bg_vmove`) using any data-driven [`DynamicVehicleSpec`].
///
/// Runs the exact same fixed-step raycast-suspension solver as [`vmove`], guaranteeing
/// bit-identical simulation between built-in [`VehicleSpec`] tables and parsed `.vehicle.toml`
/// definitions.
pub fn vmove_with_spec(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    spec: &DynamicVehicleSpec,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
    cfg: &VmoveConfig,
) {
    let chassis_spec = spec.as_chassis_ref();
    vmove_inner(state, input, &chassis_spec, world, pass_entity_num, cfg);
}

fn vmove_inner(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    spec: &chassis::ChassisSpecRef<'_>,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
    cfg: &VmoveConfig,
) {
    let step_msec = cfg.pmove_msec.clamp(1, 33);
    if input.server_time <= state.command_time {
        return;
    }

    // Clamp catch-up window after stalls just like `bg_pmove`.
    if input.server_time - state.command_time > step_msec * MAX_VMOVE_STEPS_PER_CMD {
        state.command_time = input.server_time - step_msec * MAX_VMOVE_STEPS_PER_CMD;
    }

    let mut steps = 0;
    while state.command_time < input.server_time && steps < MAX_VMOVE_STEPS_PER_CMD {
        let next_time = (state.command_time + step_msec).min(input.server_time);
        let msec = next_time - state.command_time;
        state.command_time = next_time;
        if msec > 0 {
            chassis::vmove_single(state, input, spec, msec, world, pass_entity_num, cfg);
        }
        steps += 1;
    }
}

#[cfg(test)]
mod tests;
