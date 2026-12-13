//! `script_mover` tank top MG `MOUNT` approach, arc-bounded gunnery, and overheat controller.

use etgold_physics::{normalize_deg_360, shortest_deg_delta};
use glam::Vec3;

use crate::bots::classic_modes::{DEFAULT_MG42_HALF_HARC_DEG, EmplacementArcParams};
use crate::bots::locomotion::look_angles_to;

/// Reach radius (Quake units) within which a bot can press `+activate` to mount a tank top MG.
pub const TANK_TOP_MG_MOUNT_RADIUS: f32 = 108.0;

/// Barrel heat fraction (`0.0..=1.0`) at which a tank top MG gunner pauses bursts.
pub const TANK_TOP_MG_HEAT_PAUSE: f32 = 0.80;

/// Barrel heat fraction (`0.0..=1.0`) below which a cooling tank top MG gunner resumes firing.
pub const TANK_TOP_MG_HEAT_RESUME: f32 = 0.42;

/// Cooldown (ms) after dismounting a tank top MG before the bot may re-mount.
pub const TANK_TOP_MG_DISMOUNT_COOLDOWN_MS: i32 = 4_000;

/// Geometric & arc parameters for a `script_mover` tank top MG (`MOUNT` goal).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankMountSpec {
    /// World-space position of the tank MG mount point.
    pub mount_origin: Vec3,
    /// Current hull yaw of the moving `script_mover` tank in degrees.
    pub hull_yaw_deg: f32,
    /// Relative center yaw offset of the MG arc from `hull_yaw_deg` (usually `0.0`).
    pub arc_offset_yaw_deg: f32,
    /// Half horizontal firing arc in degrees (`57.5` for limited bow/pintle MG, `180.0` for 360°
    /// turret top MG).
    pub half_h_arc_deg: f32,
    /// Minimum pitch in degrees (negative looks up in id Tech 3).
    pub min_pitch_deg: f32,
    /// Maximum pitch in degrees (positive looks down in id Tech 3).
    pub max_pitch_deg: f32,
    /// Maximum distance (Quake units) from `mount_origin` to press `+activate`.
    pub mount_radius: f32,
}

impl Default for TankMountSpec {
    fn default() -> Self {
        Self {
            mount_origin: Vec3::ZERO,
            hull_yaw_deg: 0.0,
            arc_offset_yaw_deg: 0.0,
            half_h_arc_deg: DEFAULT_MG42_HALF_HARC_DEG,
            min_pitch_deg: -35.0,
            max_pitch_deg: 25.0,
            mount_radius: TANK_TOP_MG_MOUNT_RADIUS,
        }
    }
}

impl TankMountSpec {
    /// Resolve the world-space [`EmplacementArcParams`] for the tank's current hull yaw.
    #[inline]
    #[must_use]
    pub fn world_arc(&self) -> EmplacementArcParams {
        EmplacementArcParams {
            center_yaw_deg: normalize_deg_360(self.hull_yaw_deg + self.arc_offset_yaw_deg),
            half_h_arc_deg: self.half_h_arc_deg.clamp(5.0, 180.0),
            min_pitch_deg: self.min_pitch_deg,
            max_pitch_deg: self.max_pitch_deg,
        }
    }
}

/// Reason a bot dismounts a `script_mover` tank top MG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TankMountDismountReason {
    TankDamaged,
    LowHealth,
    FlankedOutsideArc,
    VehicleAtDestination,
}

/// Per-tick observation supplied to [`TankMountController::step`].
#[derive(Debug, Clone, Copy)]
pub struct TankMountStepInput<'a> {
    pub now_ms: i32,
    pub dt_ms: u32,
    pub bot_origin: Vec3,
    pub eye_height: f32,
    pub is_mounted: bool,
    /// Current mounted MG barrel heat fraction (`0.0..=1.0`).
    pub barrel_heat: f32,
    /// Current bot health fraction (`0.0..=1.0`).
    pub health_fraction: f32,
    /// `true` when the tank itself is damaged/immobilized and needs Engineer repair.
    pub tank_damaged: bool,
    /// `true` when the tank has finished its track route.
    pub at_destination: bool,
    pub spec: TankMountSpec,
    /// Visible hostile world torso positions in Z-up Quake units.
    pub visible_enemies: &'a [Vec3],
    /// Direction from gunner toward a recent flanking attacker, if any.
    pub incoming_damage_dir: Option<Vec3>,
}

/// Per-tick command output produced by [`TankMountController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankMountStepOutput {
    /// When unmounted, the world position the bot should approach to mount.
    pub approach_pos: Option<Vec3>,
    /// Desired `[pitch_deg, yaw_deg]` view angles.
    pub aim_angles_deg: [f32; 2],
    /// `true` when the gunner should hold `+attack`.
    pub fire: bool,
    /// `true` when the bot should press `+activate` (to mount or dismount).
    pub press_activate: bool,
    /// Populated when the gunner intentionally dismounts this tick.
    pub dismount_reason: Option<TankMountDismountReason>,
    /// `true` while post-dismount cooldown suppresses immediate re-mounting.
    pub in_cooldown: bool,
}

/// Stateful controller for Classic `script_mover` tank top MG mounting, arc-bounded gunnery, and
/// barrel overheat discipline.
#[derive(Debug, Clone, Copy, Default)]
pub struct TankMountController {
    cooling_barrel: bool,
    scan_phase: f32,
    scan_dir: f32,
    activate_pulse: bool,
    dismount_cooldown_until_ms: i32,
}

impl TankMountController {
    /// Create a fresh tank top MG controller.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cooling_barrel: false,
            scan_phase: 0.0,
            scan_dir: 1.0,
            activate_pulse: false,
            dismount_cooldown_until_ms: i32::MIN / 2,
        }
    }

    /// Reset transient heat, scan, and cooldown state (e.g. on respawn or map change).
    pub fn reset(&mut self) {
        self.cooling_barrel = false;
        self.scan_phase = 0.0;
        self.scan_dir = 1.0;
        self.activate_pulse = false;
        self.dismount_cooldown_until_ms = i32::MIN / 2;
    }

    /// Returns `true` while the barrel is cooling down under heat hysteresis.
    #[inline]
    #[must_use]
    pub const fn is_cooling(&self) -> bool {
        self.cooling_barrel
    }

    /// Advance one tick of tank top MG approach/mount or mounted gunnery.
    pub fn step(&mut self, input: &TankMountStepInput<'_>) -> TankMountStepOutput {
        let eye = input.bot_origin + Vec3::new(0.0, 0.0, input.eye_height);
        let arc = input.spec.world_arc();

        if !input.is_mounted {
            let in_cooldown = input.now_ms < self.dismount_cooldown_until_ms;
            let (pitch, yaw) = look_angles_to(eye, input.spec.mount_origin);
            let in_reach =
                input.bot_origin.distance(input.spec.mount_origin) <= input.spec.mount_radius;
            let press_activate = if !in_cooldown && !input.tank_damaged && in_reach {
                self.activate_pulse = !self.activate_pulse;
                self.activate_pulse
            } else {
                self.activate_pulse = false;
                false
            };
            return TankMountStepOutput {
                approach_pos: (!in_cooldown && !input.tank_damaged)
                    .then_some(input.spec.mount_origin),
                aim_angles_deg: [pitch, yaw],
                fire: false,
                press_activate,
                dismount_reason: None,
                in_cooldown,
            };
        }

        let dismount_reason = if input.tank_damaged {
            Some(TankMountDismountReason::TankDamaged)
        } else if input.at_destination {
            Some(TankMountDismountReason::VehicleAtDestination)
        } else if input.health_fraction < 0.25 {
            Some(TankMountDismountReason::LowHealth)
        } else if let Some(dmg_dir) = input.incoming_damage_dir
            && !arc.contains_direction(dmg_dir)
        {
            Some(TankMountDismountReason::FlankedOutsideArc)
        } else {
            None
        };

        if let Some(reason) = dismount_reason {
            self.dismount_cooldown_until_ms = input
                .now_ms
                .saturating_add(TANK_TOP_MG_DISMOUNT_COOLDOWN_MS);
            self.cooling_barrel = false;
            return TankMountStepOutput {
                approach_pos: None,
                aim_angles_deg: [0.0, arc.center_yaw_deg],
                fire: false,
                press_activate: true,
                dismount_reason: Some(reason),
                in_cooldown: true,
            };
        }

        if input.barrel_heat >= TANK_TOP_MG_HEAT_PAUSE {
            self.cooling_barrel = true;
        } else if input.barrel_heat <= TANK_TOP_MG_HEAT_RESUME {
            self.cooling_barrel = false;
        }

        let mut best_target: Option<([f32; 2], f32)> = None;
        for &enemy_pos in input.visible_enemies {
            if !enemy_pos.is_finite() {
                continue;
            }
            let (pitch, yaw) = look_angles_to(eye, enemy_pos);
            if !arc.contains_angles(pitch, yaw) {
                continue;
            }
            let dist_sq = eye.distance_squared(enemy_pos);
            if best_target.is_none_or(|(_, prev_sq)| dist_sq < prev_sq) {
                best_target = Some(([pitch, yaw], dist_sq));
            }
        }

        if let Some((aim_angles_deg, _)) = best_target {
            return TankMountStepOutput {
                approach_pos: None,
                aim_angles_deg,
                fire: !self.cooling_barrel,
                press_activate: false,
                dismount_reason: None,
                in_cooldown: false,
            };
        }

        if self.scan_dir == 0.0 {
            self.scan_dir = 1.0;
        }
        let dt_secs = (input.dt_ms as f32) * 0.001;
        self.scan_phase += self.scan_dir * dt_secs * 0.55;
        if self.scan_phase >= 1.0 {
            self.scan_phase = 1.0;
            self.scan_dir = -1.0;
        } else if self.scan_phase <= -1.0 {
            self.scan_phase = -1.0;
            self.scan_dir = 1.0;
        }
        let sweep_half = arc.half_h_arc_deg.min(60.0) * 0.8;
        let sweep_yaw = normalize_deg_360(arc.center_yaw_deg + self.scan_phase * sweep_half);

        TankMountStepOutput {
            approach_pos: None,
            aim_angles_deg: [0.0, sweep_yaw],
            fire: false,
            press_activate: false,
            dismount_reason: None,
            in_cooldown: false,
        }
    }
}

/// Shortest angular alignment helper used by mounted/switch controllers.
#[inline]
#[must_use]
pub fn within_aim_tolerance(
    current_pitch: f32,
    current_yaw: f32,
    target_pitch: f32,
    target_yaw: f32,
    tol_deg: f32,
) -> bool {
    (target_pitch - current_pitch).abs() <= tol_deg
        && shortest_deg_delta(current_yaw, target_yaw).abs() <= tol_deg
}
