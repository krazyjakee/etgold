//! Classic W:ET traversal and world-interaction controllers for native `etgold-server` bots:
//! - [`mover`]: Dynamic `script_mover` hull-offset escort solver (crush/track avoidance), tank
//!   top MG `MOUNT` controller with arc-bounded gunnery and barrel overheat discipline, and
//!   wait-board-ride-disembark state machine for trams, trains, boats, and lifts (with paired
//!   `func_button` calling).
//! - [`interact`]: `SwitchInteractionController` (`+activate` and shootable `func_button` switches
//!   with state-change verification), manual/team-only door checks (including disguised Covert
//!   Ops), crouch/prone duct posture selection, and blocking breakable (`func_explosive` glass,
//!   wood, grates) detection and clearing without stuck-recovery loops.
//! - [`medium`]: `SURF_LADDER` alignment and anti-oscillation climb/descend/dismount hysteresis,
//!   underwater breathing/surfacing/exit control, and `ENAV1`/`.way` off-mesh traversal (jump,
//!   sprint-jump, crouch-jump, ledge-drop, prone tunnel, jump pad, teleporter).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

pub mod interact;
pub mod medium;
pub mod mover;

#[cfg(test)]
mod tests;

use glam::Vec3;

pub use interact::{
    BREAKABLE_CLEAR_TIMEOUT_MS, BREAKABLE_DETECT_RANGE, BREAKABLE_MELEE_RANGE,
    BreakableClearState, BreakableObstacle, DoorAccessSpec, DoorInteractionDecision, DuctPosture,
    SWITCH_ACTIVATE_RADIUS, SWITCH_AIM_TOLERANCE_DEG, SWITCH_MAX_RETRIES, SWITCH_SHOOT_RADIUS,
    SWITCH_VERIFY_WAIT_MS, SwitchInteractionController, SwitchKind, SwitchObservation, SwitchPhase,
    SwitchSpec, SwitchStepOutput, detect_blocking_breakable, duct_posture_for_area_flags,
    evaluate_door_interaction, segment_intersects_aabb_3d, select_breakable_weapon,
};
pub use medium::{
    LADDER_BOTTOM_DISMOUNT_Z, LADDER_CLIMB_PITCH_DEG, LADDER_DESCEND_PITCH_DEG,
    LADDER_DISMOUNT_COOLDOWN_MS, LADDER_TOP_DISMOUNT_Z, LadderPhase, LadderStepInput,
    LadderStepOutput, LadderTraversalState, OffMeshMoveKind, OffMeshStepInput, OffMeshStepOutput,
    OffMeshTraversalState, PRONE_TOGGLE_COOLDOWN_MS, WATER_SURFACE_RESUME_AIR_MS, WaterNavMode,
    WaterStepInput, WaterStepOutput, WaterTraversalState, classify_offmesh_link,
    probe_ladder_normal,
};
pub use mover::{
    EscortSlotPlan, MOVER_CRUSH_MARGIN, MOVER_FORWARD_CRUSH_LEAD_SEC, MOVER_MAX_LEAD_DIST,
    RIDE_CALL_RETRY_MS, RIDE_MAX_BOARD_SPEED, RIDE_STATION_ARRIVE_RADIUS, RIDE_WAIT_TIMEOUT_MS,
    RideMoverCommand, RideMoverController, RideMoverObservation, RideMoverPhase, RideMoverSpec,
    ScriptMoverKinematics, TANK_TOP_MG_DISMOUNT_COOLDOWN_MS, TANK_TOP_MG_HEAT_PAUSE,
    TANK_TOP_MG_HEAT_RESUME, TANK_TOP_MG_MOUNT_RADIUS, TankMountController,
    TankMountDismountReason, TankMountSpec, TankMountStepInput, TankMountStepOutput,
    is_point_in_mover_crush_zone, solve_script_mover_escort_pos, within_aim_tolerance,
};

/// Composite per-bot traversal and world-interaction state embedded inside
/// [`crate::bots::locomotion::BotLocomotionState`].
#[derive(Debug, Clone, Default)]
pub struct BotTraversalState {
    pub ladder: LadderTraversalState,
    pub water: WaterTraversalState,
    pub offmesh: OffMeshTraversalState,
    pub breakable: BreakableClearState,
    pub switch: SwitchInteractionController,
    pub ride: RideMoverController,
    pub tank_mount: TankMountController,
    /// Last sampled `(inline_model, origin, server_time_ms)` used to derive instantaneous velocity
    /// and heading of a tracked Classic `script_mover`.
    last_mover_sample: Option<(i32, Vec3, i32)>,
    /// Cached derived mover velocity (Quake units/sec) and yaw (degrees).
    last_mover_velocity: Vec3,
    last_mover_yaw_deg: f32,
    /// Transient per-tick pause flag raised by active switch/lift/door interactions.
    pub interaction_pause_stuck: bool,
}

impl BotTraversalState {
    /// Create a fresh per-bot traversal state bundle.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ladder: LadderTraversalState::new(),
            water: WaterTraversalState::new(),
            offmesh: OffMeshTraversalState::new(),
            breakable: BreakableClearState::new(),
            switch: SwitchInteractionController::new(),
            ride: RideMoverController::new(),
            tank_mount: TankMountController::new(),
            last_mover_sample: None,
            last_mover_velocity: Vec3::ZERO,
            last_mover_yaw_deg: 0.0,
            interaction_pause_stuck: false,
        }
    }

    /// Reset all transient traversal controllers (on death, path clear, or map change).
    pub fn reset(&mut self) {
        self.ladder.reset();
        self.water.reset();
        self.offmesh.reset();
        self.breakable.reset();
        self.switch.reset();
        self.ride.reset();
        self.tank_mount.reset();
        self.last_mover_sample = None;
        self.last_mover_velocity = Vec3::ZERO;
        self.last_mover_yaw_deg = 0.0;
        self.interaction_pause_stuck = false;
    }

    /// Update derived velocity and heading yaw for tracked `script_mover` `inline_model` at
    /// `origin` and `now_ms`, returning `(velocity, yaw_deg)`.
    pub fn sample_mover_motion(
        &mut self,
        inline_model: i32,
        origin: Vec3,
        now_ms: i32,
    ) -> (Vec3, f32) {
        if !origin.is_finite() {
            return (Vec3::ZERO, self.last_mover_yaw_deg);
        }
        if let Some((prev_model, prev_origin, prev_ms)) = self.last_mover_sample
            && prev_model == inline_model
        {
            let dt_ms = now_ms.saturating_sub(prev_ms);
            if dt_ms > 0 && dt_ms <= 2_000 {
                let dt_sec = (dt_ms as f32) * 0.001;
                let vel = (origin - prev_origin) / dt_sec;
                self.last_mover_velocity = vel;
                let xy = vel.truncate();
                if xy.length_squared() > 16.0 {
                    self.last_mover_yaw_deg = xy.y.atan2(xy.x).to_degrees();
                }
                self.last_mover_sample = Some((inline_model, origin, now_ms));
                return (self.last_mover_velocity, self.last_mover_yaw_deg);
            }
            if dt_ms == 0 {
                return (self.last_mover_velocity, self.last_mover_yaw_deg);
            }
        }
        self.last_mover_sample = Some((inline_model, origin, now_ms));
        self.last_mover_velocity = Vec3::ZERO;
        (self.last_mover_velocity, self.last_mover_yaw_deg)
    }
}
