use etgold_physics::{normalize_deg_360, shortest_deg_delta};
use glam::Vec3;

use super::types::{
    DEFAULT_MG42_HALF_HARC_DEG, DEFAULT_MG42_VARC_DEG, MG42_OVERHEAT_PAUSE_THRESHOLD,
    MG42_OVERHEAT_RESUME_THRESHOLD,
};
use crate::bots::locomotion::look_angles_to;

/// Horizontal and vertical firing arc limits of a static `misc_mg42` / `misc_aagun` emplacement
/// (equivalent to Omni-bot `ParamsMG42Info`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmplacementArcParams {
    pub center_yaw_deg: f32,
    pub half_h_arc_deg: f32,
    pub min_pitch_deg: f32,
    pub max_pitch_deg: f32,
}

impl Default for EmplacementArcParams {
    fn default() -> Self {
        Self {
            center_yaw_deg: 0.0,
            half_h_arc_deg: DEFAULT_MG42_HALF_HARC_DEG,
            min_pitch_deg: -DEFAULT_MG42_VARC_DEG,
            max_pitch_deg: DEFAULT_MG42_VARC_DEG,
        }
    }
}

impl EmplacementArcParams {
    /// Returns `true` if a `(pitch, yaw)` look angle lies within the emplacement's firing cone.
    #[must_use]
    pub fn contains_angles(&self, pitch_deg: f32, yaw_deg: f32) -> bool {
        let dyaw = shortest_deg_delta(self.center_yaw_deg, yaw_deg).abs();
        dyaw <= self.half_h_arc_deg
            && pitch_deg >= self.min_pitch_deg
            && pitch_deg <= self.max_pitch_deg
    }

    /// Returns `true` if a world direction vector `dir` lies inside the horizontal firing arc.
    #[must_use]
    pub fn contains_direction(&self, dir: Vec3) -> bool {
        if !dir.is_finite() || dir.length_squared() < 1e-6 {
            return false;
        }
        let (pitch, yaw) = look_angles_to(Vec3::ZERO, dir);
        self.contains_angles(pitch, yaw)
    }
}

/// Reason a bot chooses to dismount a static MG42 / AA gun emplacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmplacementDismountReason {
    EmplacementBroken,
    FlankedOutsideArc,
    LowHealth,
}

/// Per-tick observation passed into [`EmplacementController::step`].
#[derive(Debug, Clone, Copy)]
pub struct EmplacementStepInput<'a> {
    pub gunner_pos: Vec3,
    pub dt_ms: u32,
    /// Current barrel heat fraction (`0.0..=1.0`).
    pub barrel_heat: f32,
    /// `false` if the emplacement was destroyed/disabled.
    pub intact: bool,
    /// Current bot health fraction (`0.0..=1.0`).
    pub health_fraction: f32,
    /// Visible hostile positions in Z-up world coordinates.
    pub visible_enemies: &'a [Vec3],
    /// Direction from gunner toward the attacker of recent incoming damage, if any.
    pub incoming_damage_dir: Option<Vec3>,
}

/// Per-tick aiming, burst-fire, and dismount output from [`EmplacementController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmplacementStepOutput {
    /// Desired `[pitch_deg, yaw_deg]` look angles inside the emplacement arc.
    pub aim_angles_deg: [f32; 2],
    /// `true` when trigger should be held this tick.
    pub fire: bool,
    /// `true` when the bot should press `+activate` to dismount and return to foot combat.
    pub dismount: bool,
    pub dismount_reason: Option<EmplacementDismountReason>,
}

/// Stateful controller for static `misc_mg42` / `misc_aagun` gunners handling left/center/right
/// arc scanning, barrel heat discipline, and flanked dismounts.
#[derive(Debug, Clone, Copy)]
pub struct EmplacementController {
    pub arc: EmplacementArcParams,
    scan_phase: f32,
    scan_dir: f32,
    cooling_barrel: bool,
}

impl EmplacementController {
    /// Create a controller bound to `arc`.
    #[must_use]
    pub const fn new(arc: EmplacementArcParams) -> Self {
        Self {
            arc,
            scan_phase: 0.0,
            scan_dir: 1.0,
            cooling_barrel: false,
        }
    }

    /// Advance one tick of static emplacement gunnery.
    pub fn step(&mut self, input: &EmplacementStepInput<'_>) -> EmplacementStepOutput {
        if !input.intact {
            return EmplacementStepOutput {
                aim_angles_deg: [0.0, self.arc.center_yaw_deg],
                fire: false,
                dismount: true,
                dismount_reason: Some(EmplacementDismountReason::EmplacementBroken),
            };
        }
        if input.health_fraction < 0.28 {
            return EmplacementStepOutput {
                aim_angles_deg: [0.0, self.arc.center_yaw_deg],
                fire: false,
                dismount: true,
                dismount_reason: Some(EmplacementDismountReason::LowHealth),
            };
        }
        if let Some(dmg_dir) = input.incoming_damage_dir
            && !self.arc.contains_direction(dmg_dir)
        {
            return EmplacementStepOutput {
                aim_angles_deg: [0.0, self.arc.center_yaw_deg],
                fire: false,
                dismount: true,
                dismount_reason: Some(EmplacementDismountReason::FlankedOutsideArc),
            };
        }

        // Hysteresis barrel-heat discipline so the MG42 never locks up overheated.
        if input.barrel_heat >= MG42_OVERHEAT_PAUSE_THRESHOLD {
            self.cooling_barrel = true;
        } else if input.barrel_heat <= MG42_OVERHEAT_RESUME_THRESHOLD {
            self.cooling_barrel = false;
        }

        let mut best_target: Option<([f32; 2], f32)> = None;
        for &enemy_pos in input.visible_enemies {
            if !enemy_pos.is_finite() {
                continue;
            }
            let (pitch, yaw) = look_angles_to(input.gunner_pos, enemy_pos);
            if !self.arc.contains_angles(pitch, yaw) {
                continue;
            }
            let dist_sq = input.gunner_pos.distance_squared(enemy_pos);
            if best_target.is_none_or(|(_, prev_sq)| dist_sq < prev_sq) {
                best_target = Some(([pitch, yaw], dist_sq));
            }
        }

        if let Some((aim_angles_deg, _)) = best_target {
            return EmplacementStepOutput {
                aim_angles_deg,
                fire: !self.cooling_barrel,
                dismount: false,
                dismount_reason: None,
            };
        }

        // No target inside arc: smoothly sweep left -> center -> right within 80% of half_h_arc.
        let dt_secs = (input.dt_ms as f32) * 0.001;
        self.scan_phase += self.scan_dir * dt_secs * 0.65;
        if self.scan_phase >= 1.0 {
            self.scan_phase = 1.0;
            self.scan_dir = -1.0;
        } else if self.scan_phase <= -1.0 {
            self.scan_phase = -1.0;
            self.scan_dir = 1.0;
        }
        let offset_yaw = self.scan_phase * self.arc.half_h_arc_deg * 0.8;
        let sweep_yaw = normalize_deg_360(self.arc.center_yaw_deg + offset_yaw);

        EmplacementStepOutput {
            aim_angles_deg: [0.0, sweep_yaw],
            fire: false,
            dismount: false,
            dismount_reason: None,
        }
    }
}
