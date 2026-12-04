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

pub use camera::{
    CHASE_ARM_IN_SEC, CHASE_ARM_OUT_SEC, CHASE_CAM_SUSPENSION_FOLLOW, CHASE_PIVOT_SMOOTH_SEC,
    VehicleCameraMode, VehicleCameraPose, VehiclePresentation, compute_vehicle_camera,
    local_vehicle_view,
};
pub use hud::{
    VehicleHudSeat, VehicleHudState, build_vehicle_hud, resolve_seated_entity_pose,
    seated_crew_pose,
};
pub use motion::{
    POSE_SMOOTH_ANGLE_SEC, POSE_SMOOTH_POSITION_SEC, POSE_SMOOTH_RATE_SEC, POSE_SMOOTH_SNAP_DEG,
    POSE_SMOOTH_SNAP_DIST, SUSPENSION_STEP_SEC, SuspensionOffset, SuspensionTuning,
    TANK_SUSPENSION, TRUCK_SUSPENSION, VehiclePoseSmoother, VehicleSuspensionFx, exp_blend,
    lerp_vehicle_state, smooth_damp, suspension_tuning,
};
pub use predictor::{
    ClientVehiclePredictor, LocalSeatedVehicle, VEHICLE_ERROR_DECAY_MS, interpolated_vehicle_move,
    net_state_to_vehicle_move,
};
