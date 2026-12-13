//! `script_mover` escort hull-offset solver, tank top MG `MOUNT` controller, and
//! wait-board-ride-disembark state machine for Classic W:ET trams, trains, boats, and lifts.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

mod escort;
mod ride;
mod tank_mount;

pub use escort::{
    EscortSlotPlan, MOVER_CRUSH_MARGIN, MOVER_FORWARD_CRUSH_LEAD_SEC, MOVER_MAX_LEAD_DIST,
    ScriptMoverKinematics, is_point_in_mover_crush_zone, solve_script_mover_escort_pos,
};
pub use ride::{
    RIDE_CALL_RETRY_MS, RIDE_MAX_BOARD_SPEED, RIDE_STATION_ARRIVE_RADIUS, RIDE_WAIT_TIMEOUT_MS,
    RideMoverCommand, RideMoverController, RideMoverObservation, RideMoverPhase, RideMoverSpec,
};
pub use tank_mount::{
    TANK_TOP_MG_DISMOUNT_COOLDOWN_MS, TANK_TOP_MG_HEAT_PAUSE, TANK_TOP_MG_HEAT_RESUME,
    TANK_TOP_MG_MOUNT_RADIUS, TankMountController, TankMountDismountReason, TankMountSpec,
    TankMountStepInput, TankMountStepOutput, within_aim_tolerance,
};
