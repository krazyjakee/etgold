//! Client-side drivable vehicle prediction, seat-parented entity pose resolution, camera
//! calculation, and pure-Rust vehicle HUD view-model.
//!
//! Strictly pure Rust (Bevy-free) in native id Tech 3 **Z-up `f32`** Quake units.
//!
//! Presentation: the camera and the hull renderer share [`VehiclePresentation`]: the driver's
//! predicted hull blended between its last two command ticks, or the pose-smoothed interpolated
//! hull for other seats, plus a client-only cosmetic sprung body ([`VehicleSuspensionFx`]) and a
//! smoothed chase-camera pivot / collision arm.

mod camera;
mod hud;
mod motion;
mod predictor;
#[cfg(test)]
mod tests;

use std::sync::{Arc, LazyLock};

use etgold_net::{VehicleNetState, vehicle_def_id_from_wire_u8};
use etgold_physics::{DynamicVehicleSpec, VehicleDefId, VehicleDefRegistry, VehicleType};

pub use camera::{
    CHASE_ARM_IN_SEC, CHASE_ARM_OUT_SEC, CHASE_CAM_SUSPENSION_FOLLOW, CHASE_PIVOT_SMOOTH_SEC,
    VehicleCameraMode, VehicleCameraPose, VehiclePresentation, compute_vehicle_camera,
    compute_vehicle_camera_with_spec, local_vehicle_view,
};
pub use hud::{
    VehicleHudSeat, VehicleHudState, build_vehicle_hud, build_vehicle_hud_with_registry,
    resolve_seated_entity_pose, resolve_seated_entity_pose_with_registry, seated_crew_pose,
    seated_crew_pose_with_registry,
};
pub use motion::{
    POSE_SMOOTH_ANGLE_SEC, POSE_SMOOTH_POSITION_SEC, POSE_SMOOTH_RATE_SEC, POSE_SMOOTH_SNAP_DEG,
    POSE_SMOOTH_SNAP_DIST, SUSPENSION_STEP_SEC, SuspensionOffset, SuspensionTuning,
    TANK_SUSPENSION, TRUCK_SUSPENSION, VehiclePoseSmoother, VehicleSuspensionFx, exp_blend,
    lerp_vehicle_state, smooth_damp, suspension_tuning, suspension_tuning_for_spec,
};
pub use predictor::{
    ClientVehiclePredictor, LocalSeatedVehicle, VEHICLE_ERROR_DECAY_MS, interpolated_vehicle_move,
    interpolated_vehicle_move_with_registry, net_state_to_vehicle_move,
    net_state_to_vehicle_move_with_registry, net_state_to_vehicle_move_with_spec,
};

/// Shared read-only built-in vehicle registry (`tank` = 0, `transport_truck` = 1) reused by legacy
/// helpers that do not accept an explicit [`VehicleDefRegistry`].
static BUILTIN_VEHICLE_REGISTRY: LazyLock<Arc<VehicleDefRegistry>> =
    LazyLock::new(|| Arc::new(VehicleDefRegistry::with_builtins()));

/// Borrow the cached built-in [`VehicleDefRegistry`] (`tank` and `transport_truck`).
#[must_use]
pub fn builtin_vehicle_registry() -> &'static Arc<VehicleDefRegistry> {
    &BUILTIN_VEHICLE_REGISTRY
}

/// Decode the wire [`VehicleDefId`] carried inside a [`VehicleNetState`].
#[must_use]
pub const fn decode_vehicle_def_id(net: &VehicleNetState) -> Option<VehicleDefId> {
    match vehicle_def_id_from_wire_u8(net.vehicle_type_id) {
        Some(raw) => Some(VehicleDefId(raw)),
        None => None,
    }
}

/// Legacy/fallback [`VehicleType`] for any [`DynamicVehicleSpec`] (preserves exact built-ins and
/// maps custom tracked/wheeled definitions to `Tank`/`TransportTruck`).
#[must_use]
pub const fn fallback_vehicle_type_for_spec(spec: &DynamicVehicleSpec) -> VehicleType {
    match spec.legacy_vehicle_type {
        Some(vtype) => vtype,
        None if spec.tracked => VehicleType::Tank,
        None => VehicleType::TransportTruck,
    }
}
