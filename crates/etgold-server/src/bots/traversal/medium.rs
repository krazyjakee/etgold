//! Ladder (`SURF_LADDER`), water breathing/exit, and `ENAV1`/`.way` off-mesh traversal controllers
//! (jump, sprint-jump, crouch-jump, ledge-drop, prone tunnel, jump pad, teleporter).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`), calibrated to
//! `etgold_physics::bg_move` (`PM_CheckLadderMove`, `PM_LadderMove`, `PM_CheckWaterJump`,
//! `PM_WaterMove`).

use etgold_bsp::{
    NAV_AREA_CROUCH, NAV_AREA_DROP, NAV_AREA_JUMP_PAD, NAV_AREA_LADDER, NAV_AREA_PRONE,
    NAV_AREA_TELEPORT,
};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, MASK_PLAYERSOLID, STAND_MAXS, STAND_MINS, SURF_LADDER,
    shortest_deg_delta,
};
use glam::{Vec2, Vec3};

use crate::bots::locomotion::{
    WATER_SURFACE_AIR_THRESHOLD_MS, look_angles_to, weapon_can_fire_underwater,
};

/// Pitch angle (degrees) for full-speed upward ladder climbing in W:ET `PM_LadderMove`
/// (`upscale = ((forward.z + 0.5) * 2.5).clamp(-1.0, 1.0)` -> `+1.0` at `-50°`).
pub const LADDER_CLIMB_PITCH_DEG: f32 = -50.0;

/// Pitch angle (degrees) for full-speed controlled downward ladder descent in W:ET `PM_LadderMove`
/// (`forward.z = -sin(72°) = -0.951` -> `upscale = -1.0`).
pub const LADDER_DESCEND_PITCH_DEG: f32 = 72.0;

/// Anti-oscillation cooldown (ms) after dismounting a ladder top/bottom before re-latching.
pub const LADDER_DISMOUNT_COOLDOWN_MS: u32 = 450;

/// Vertical threshold (Quake units) below a ladder top exit at which top-dismount begins.
pub const LADDER_TOP_DISMOUNT_Z: f32 = 14.0;

/// Vertical threshold (Quake units) above a ladder bottom exit at which bottom-dismount begins.
pub const LADDER_BOTTOM_DISMOUNT_Z: f32 = 20.0;

/// Breath level (`STAT_AIRLEFT` ms) above which a surfacing bot resumes submerged diving
/// (hysteresis above [`WATER_SURFACE_AIR_THRESHOLD_MS`] prevents bobbing at 5s).
pub const WATER_SURFACE_RESUME_AIR_MS: i32 = 10_500;

/// Minimum cooldown (ms) between rising-edge `WBUTTON_PRONE` toggles so bots never thrash stance.
pub const PRONE_TOGGLE_COOLDOWN_MS: u32 = 550;

/// Probe surrounding `SURF_LADDER` geometry around `origin` using the W:ET player hull and return
/// the outward normal of the closest ladder face, if found.
#[must_use]
pub fn probe_ladder_normal(
    world: &dyn CollisionWorld,
    origin: Vec3,
    hint_dir_xy: Option<Vec2>,
) -> Option<Vec3> {
    if !origin.is_finite() {
        return None;
    }
    let mut dirs: Vec<Vec2> = Vec::with_capacity(9);
    if let Some(h) = hint_dir_xy.filter(|v| v.is_finite() && v.length_squared() > 1e-4) {
        dirs.push(h.normalize());
    }
    const D: f32 = std::f32::consts::FRAC_1_SQRT_2;
    const CARDINALS: [Vec2; 8] = [
        Vec2::new(1.0, 0.0),
        Vec2::new(-1.0, 0.0),
        Vec2::new(0.0, 1.0),
        Vec2::new(0.0, -1.0),
        Vec2::new(D, D),
        Vec2::new(-D, D),
        Vec2::new(-D, -D),
        Vec2::new(D, -D),
    ];
    dirs.extend_from_slice(&CARDINALS);

    let mut best: Option<(f32, Vec3)> = None;
    for dir in dirs {
        let end = origin + Vec3::new(dir.x * 36.0, dir.y * 36.0, 0.0);
        let tr = world.box_trace(
            origin,
            end,
            STAND_MINS,
            STAND_MAXS,
            ENTITYNUM_NONE as usize,
            MASK_PLAYERSOLID & !etgold_physics::CONTENTS_BODY,
        );
        if tr.fraction < 1.0
            && (tr.surface_flags & SURF_LADDER) != 0
            && tr.plane_normal.is_finite()
            && tr.plane_normal.truncate().length_squared() > 0.25
            && best.is_none_or(|(prev_f, _)| tr.fraction < prev_f)
        {
            best = Some((tr.fraction, tr.plane_normal.normalize()));
        }
    }
    best.map(|(_, n)| n)
}

/// Active phase of [`LadderTraversalState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum LadderPhase {
    #[default]
    Inactive,
    /// Approaching and squaring shoulders onto the `SURF_LADDER` face.
    Aligning,
    /// Ascending the ladder (`pitch = -50°`, `forward_move = 127`).
    ClimbingUp,
    /// Descending the ladder (`pitch = +72°`, `forward_move = 127`).
    Descending,
    /// Stepping cleanly onto the walkable polygon above the ladder top lip.
    DismountingTop,
    /// Stepping cleanly away from the ladder base onto the walkable polygon.
    DismountingBottom,
}

/// Per-tick input supplied to [`LadderTraversalState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LadderStepInput {
    pub dt_ms: u32,
    pub origin: Vec3,
    pub velocity: Vec3,
    pub on_ladder: bool,
    /// Active ladder waypoint position (top or bottom exit).
    pub target_pos: Vec3,
    /// Optional walkable polygon waypoint immediately after the ladder exit.
    pub next_walkable_pos: Option<Vec3>,
    /// Outward `SURF_LADDER` normal (pointing away from ladder wall toward climber), if probed.
    pub ladder_normal: Option<Vec3>,
    /// `true` if the current waypoint carries [`NAV_AREA_LADDER`].
    pub waypoint_is_ladder: bool,
}

/// Per-tick steering output emitted by [`LadderTraversalState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LadderStepOutput {
    pub phase: LadderPhase,
    pub active: bool,
    pub desired_pitch: f32,
    pub desired_yaw: f32,
    pub forward_move: i8,
    pub right_move: i8,
    pub up_move: i8,
    /// `true` once dismount completed and the caller may advance past the ladder waypoint.
    pub dismount_complete: bool,
}

/// Anti-oscillation ladder traversal controller handling `SURF_LADDER` alignment, vertical
/// climb/descent pitch control, lateral shaft centering, and clean top/bottom dismount hysteresis.
#[derive(Debug, Clone, Copy, Default)]
pub struct LadderTraversalState {
    phase: LadderPhase,
    cached_normal: Option<Vec3>,
    dismount_cooldown_ms: u32,
    dismount_elapsed_ms: u32,
    climb_ascending: bool,
}

impl LadderTraversalState {
    /// Create an inactive ladder controller.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: LadderPhase::Inactive,
            cached_normal: None,
            dismount_cooldown_ms: 0,
            dismount_elapsed_ms: 0,
            climb_ascending: true,
        }
    }

    /// Current ladder traversal phase.
    #[inline]
    #[must_use]
    pub const fn phase(&self) -> LadderPhase {
        self.phase
    }

    /// Remaining anti-oscillation dismount hysteresis cooldown (ms).
    #[inline]
    #[must_use]
    pub const fn dismount_cooldown_ms(&self) -> u32 {
        self.dismount_cooldown_ms
    }

    /// Reset state (on death, path clear, or map change).
    pub fn reset(&mut self) {
        self.phase = LadderPhase::Inactive;
        self.cached_normal = None;
        self.dismount_cooldown_ms = 0;
        self.dismount_elapsed_ms = 0;
        self.climb_ascending = true;
    }

    /// Update cached `SURF_LADDER` normal from a world probe.
    pub fn set_probed_normal(&mut self, normal: Option<Vec3>) {
        if let Some(n) = normal.filter(|v| v.is_finite() && v.truncate().length_squared() > 0.25) {
            self.cached_normal = Some(n.normalize());
        }
    }

    /// Advance ladder traversal by one tick.
    pub fn step(&mut self, input: &LadderStepInput) -> LadderStepOutput {
        self.dismount_cooldown_ms = self.dismount_cooldown_ms.saturating_sub(input.dt_ms);
        if let Some(n) = input
            .ladder_normal
            .filter(|v| v.is_finite() && v.truncate().length_squared() > 0.25)
        {
            self.cached_normal = Some(n.normalize());
        }

        let dismount_goal = input.next_walkable_pos.unwrap_or(input.target_pos);
        let to_target = input.target_pos - input.origin;
        let horiz_dist = to_target.truncate().length();

        // Handle active top/bottom dismount phases with hysteresis so bots walk cleanly onto the
        // walkable polygon instead of immediately grabbing the ladder again.
        if matches!(
            self.phase,
            LadderPhase::DismountingTop | LadderPhase::DismountingBottom
        ) {
            self.dismount_elapsed_ms = self.dismount_elapsed_ms.saturating_add(input.dt_ms);
            let (_, yaw) = look_angles_to(input.origin, dismount_goal);
            let step_over_lip = self.phase == LadderPhase::DismountingTop
                && input.on_ladder
                && self.dismount_elapsed_ms < 250;
            let cleared = (!input.on_ladder && self.dismount_elapsed_ms >= 150)
                || input.origin.truncate().distance(dismount_goal.truncate()) <= 32.0
                || self.dismount_elapsed_ms >= 650;
            if cleared {
                self.phase = LadderPhase::Inactive;
                self.dismount_elapsed_ms = 0;
                self.dismount_cooldown_ms = LADDER_DISMOUNT_COOLDOWN_MS;
                return LadderStepOutput {
                    phase: self.phase,
                    active: false,
                    desired_pitch: 0.0,
                    desired_yaw: yaw,
                    forward_move: 127,
                    right_move: 0,
                    up_move: 0,
                    dismount_complete: true,
                };
            }
            return LadderStepOutput {
                phase: self.phase,
                active: true,
                desired_pitch: 0.0,
                desired_yaw: yaw,
                forward_move: 127,
                right_move: 0,
                up_move: if step_over_lip { 127 } else { 0 },
                dismount_complete: false,
            };
        }

        // A link's entry is a walking destination on the current floor. Starting a
        // dismount from here can skip the entry and put the descent on cooldown.
        let should_engage = input.on_ladder
            || (input.waypoint_is_ladder
                && self.dismount_cooldown_ms == 0
                && (to_target.z.abs() > crate::bots::locomotion::OFFMESH_REACH_RADIUS
                    || matches!(
                        self.phase,
                        LadderPhase::ClimbingUp | LadderPhase::Descending
                    )));
        if !should_engage {
            self.phase = LadderPhase::Inactive;
            self.cached_normal = None;
            return LadderStepOutput {
                phase: LadderPhase::Inactive,
                active: false,
                desired_pitch: 0.0,
                desired_yaw: 0.0,
                forward_move: 0,
                right_move: 0,
                up_move: 0,
                dismount_complete: false,
            };
        }

        // Determine climb direction when entering or when not yet locked into a dismount.
        if matches!(self.phase, LadderPhase::Inactive | LadderPhase::Aligning) {
            self.climb_ascending = to_target.z >= -4.0;
        }

        // Check for top / bottom dismount trigger with anti-oscillation hysteresis.
        if self.climb_ascending && input.origin.z >= input.target_pos.z - LADDER_TOP_DISMOUNT_Z {
            self.phase = LadderPhase::DismountingTop;
            self.dismount_elapsed_ms = 0;
            self.dismount_cooldown_ms = LADDER_DISMOUNT_COOLDOWN_MS;
            let (_, yaw) = look_angles_to(input.origin, dismount_goal);
            return LadderStepOutput {
                phase: self.phase,
                active: true,
                desired_pitch: 0.0,
                desired_yaw: yaw,
                forward_move: 127,
                right_move: 0,
                up_move: if input.on_ladder { 127 } else { 0 },
                dismount_complete: false,
            };
        }
        if !self.climb_ascending
            && input.origin.z <= input.target_pos.z + LADDER_BOTTOM_DISMOUNT_Z
            && (!input.on_ladder || input.velocity.z.abs() < 12.0)
        {
            self.phase = LadderPhase::DismountingBottom;
            self.dismount_elapsed_ms = 0;
            self.dismount_cooldown_ms = LADDER_DISMOUNT_COOLDOWN_MS;
            let exit_dir = self
                .cached_normal
                .map_or(dismount_goal, |n| input.origin + n * 64.0);
            let exit_target = if input.next_walkable_pos.is_some() {
                dismount_goal
            } else {
                exit_dir
            };
            let (_, yaw) = look_angles_to(input.origin, exit_target);
            return LadderStepOutput {
                phase: self.phase,
                active: true,
                desired_pitch: 0.0,
                desired_yaw: yaw,
                forward_move: 127,
                right_move: 0,
                up_move: 0,
                dismount_complete: false,
            };
        }

        if !input.on_ladder {
            self.phase = LadderPhase::Aligning;
            let (p, y) = look_angles_to(input.origin, input.target_pos);
            let desired_yaw = if horiz_dist < 40.0 {
                // Ladder endpoints can sit directly above the approach point.
                // Drive through the face toward the exit instead of orbiting
                // the point while the hull is still short of the ladder.
                let into = self.cached_normal.map(|n| -n.truncate()).or_else(|| {
                    input
                        .next_walkable_pos
                        .filter(|_| self.climb_ascending)
                        .map(|p| (p - input.origin).truncate())
                });
                into.filter(|v| v.length_squared() > 1.0e-4)
                    .map_or(y, |v| v.y.atan2(v.x).to_degrees())
            } else {
                y
            };
            let desired_pitch = if self.climb_ascending {
                p.clamp(LADDER_CLIMB_PITCH_DEG, 15.0)
            } else if horiz_dist < 64.0 {
                LADDER_DESCEND_PITCH_DEG
            } else {
                p.clamp(-15.0, 55.0)
            };
            return LadderStepOutput {
                phase: self.phase,
                active: true,
                desired_pitch,
                desired_yaw,
                forward_move: 127,
                right_move: 0,
                up_move: 0,
                dismount_complete: false,
            };
        }

        // Attached to SURF_LADDER: face into ladder normal (or target XY) and drive vertical pitch.
        self.phase = if self.climb_ascending {
            LadderPhase::ClimbingUp
        } else {
            LadderPhase::Descending
        };
        let desired_pitch = if self.climb_ascending {
            LADDER_CLIMB_PITCH_DEG
        } else {
            LADDER_DESCEND_PITCH_DEG
        };

        let (_, target_yaw) = look_angles_to(input.origin, input.target_pos);
        let (desired_yaw, right_move) = if let Some(n) = self.cached_normal {
            let into = (-n.truncate()).normalize_or_zero();
            let face_yaw = if into != Vec2::ZERO {
                into.y.atan2(into.x).to_degrees()
            } else {
                target_yaw
            };
            // Lateral centering onto the ladder shaft (right = forward x +Z).
            let ladder_right = Vec2::new(into.y, -into.x);
            let lat_err = to_target.truncate().dot(ladder_right);
            let rm = if lat_err.abs() > 8.0 {
                (lat_err.clamp(-24.0, 24.0) / 24.0 * 80.0).round() as i8
            } else {
                0
            };
            (face_yaw, rm)
        } else {
            (target_yaw, 0)
        };

        LadderStepOutput {
            phase: self.phase,
            active: true,
            desired_pitch,
            desired_yaw,
            forward_move: 127,
            right_move,
            // Never jump while mid-ladder (jump detaches in bg_pmove); only step up at top lip.
            up_move: 0,
            dismount_complete: false,
        }
    }
}

/// Active water navigation mode emitted by [`WaterTraversalState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum WaterNavMode {
    #[default]
    Dry,
    /// Swimming toward a waypoint with 3D pitch control.
    Swimming,
    /// Low breath (`air_left_ms <= 5000` with hysteresis): prioritizing immediate surfacing.
    Surfacing,
    /// At waterline (`water_level == 2`) climbing out onto a ledge/ramp via `PM_CheckWaterJump`.
    ExitingToRampOrLedge,
    /// Exiting water directly onto a `SURF_LADDER` volume.
    ExitingToLadder,
}

/// Per-tick input fed into [`WaterTraversalState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterStepInput {
    pub origin: Vec3,
    pub water_level: i32,
    pub air_left_ms: i32,
    pub weapon: u8,
    pub target_pos: Option<Vec3>,
    pub target_is_water: bool,
    pub target_is_ladder: bool,
}

/// Per-tick steering and weapon-safety directive from [`WaterTraversalState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterStepOutput {
    pub mode: WaterNavMode,
    pub active: bool,
    pub desired_pitch: f32,
    pub up_move: i8,
    /// `true` when the equipped weapon cannot fire underwater and attack must be suppressed.
    pub suppress_non_waterproof_fire: bool,
    /// `true` when attempting a `PM_CheckWaterJump` ledge hop out of waist-deep water.
    pub water_jump_exit: bool,
}

/// Stateful water-navigation controller with breath surfacing hysteresis, 3D swim pitch,
/// non-waterproof fire suppression, and ramp/ladder water exit.
#[derive(Debug, Clone, Copy, Default)]
pub struct WaterTraversalState {
    surfacing_for_air: bool,
}

impl WaterTraversalState {
    /// Create a fresh water traversal controller.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            surfacing_for_air: false,
        }
    }

    /// Reset surfacing hysteresis (e.g. on respawn or path clear).
    pub fn reset(&mut self) {
        self.surfacing_for_air = false;
    }

    /// Evaluate water navigation state for one tick.
    pub fn step(&mut self, input: &WaterStepInput) -> WaterStepOutput {
        let suppress_non_waterproof_fire =
            input.water_level >= 3 && !weapon_can_fire_underwater(input.weapon);

        // Breath hysteresis: once submerged air drops below threshold, keep surfacing until head
        // clears water (`water_level < 3`) or air refills above `WATER_SURFACE_RESUME_AIR_MS`.
        if input.water_level < 3 || input.air_left_ms >= WATER_SURFACE_RESUME_AIR_MS {
            self.surfacing_for_air = false;
        } else if input.air_left_ms <= WATER_SURFACE_AIR_THRESHOLD_MS {
            self.surfacing_for_air = true;
        }

        let in_water = input.water_level >= 2 || input.target_is_water;
        if !in_water {
            return WaterStepOutput {
                mode: WaterNavMode::Dry,
                active: false,
                desired_pitch: 0.0,
                up_move: 0,
                suppress_non_waterproof_fire,
                water_jump_exit: false,
            };
        }

        let target_dz = input.target_pos.map_or(0.0, |t| t.z - input.origin.z);

        // Emergency / low-breath surfacing always wins over diving to a submerged waypoint.
        if self.surfacing_for_air
            || (input.water_level >= 3
                && (target_dz > 12.0 || (!input.target_is_water && !input.target_is_ladder)))
        {
            return WaterStepOutput {
                mode: WaterNavMode::Surfacing,
                active: true,
                desired_pitch: -48.0,
                up_move: 127,
                suppress_non_waterproof_fire,
                water_jump_exit: false,
            };
        }

        // Exiting water onto a ladder.
        if input.target_is_ladder && input.water_level >= 2 {
            return WaterStepOutput {
                mode: WaterNavMode::ExitingToLadder,
                active: true,
                desired_pitch: -35.0,
                up_move: 127,
                suppress_non_waterproof_fire,
                water_jump_exit: false,
            };
        }

        // Waist-deep waterline exit onto a bank, dock, or ramp (`PM_CheckWaterJump`).
        if input.water_level == 2 && !input.target_is_water && input.target_pos.is_some() {
            return WaterStepOutput {
                mode: WaterNavMode::ExitingToRampOrLedge,
                active: true,
                desired_pitch: -20.0,
                up_move: 127,
                suppress_non_waterproof_fire,
                water_jump_exit: true,
            };
        }

        // Standard 3D underwater swimming toward waypoint.
        let desired_pitch = input.target_pos.map_or(0.0, |t| {
            look_angles_to(input.origin, t).0.clamp(-55.0, 55.0)
        });
        let up_move = if target_dz > 12.0 {
            127
        } else if target_dz < -16.0 && input.air_left_ms > WATER_SURFACE_AIR_THRESHOLD_MS {
            -127
        } else {
            0
        };

        WaterStepOutput {
            mode: WaterNavMode::Swimming,
            active: true,
            desired_pitch,
            up_move,
            suppress_non_waterproof_fire,
            water_jump_exit: false,
        }
    }
}

/// Specific physical traversal technique required by an `ENAV1` / `.way` off-mesh link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OffMeshMoveKind {
    /// Standard jump over a small gap or step (`dz <= 44u`, `horiz <= 148u`).
    Jump,
    /// Running sprint-jump across a wide gap (`horiz > 148u`).
    SprintJump,
    /// Jump + mid-air crouch tuck onto a high ledge (`44u < dz <= 68u`) or into a crouch vent.
    CrouchJump,
    /// Controlled walk-off drop down a ledge (`NAV_AREA_DROP` or `dz < -40u`, no jump).
    LedgeDrop,
    /// Low-headroom crawl tunnel (`NAV_AREA_PRONE`).
    ProneTunnel,
    /// Launch pad (`NAV_AREA_JUMP_PAD` / `trigger_push`).
    JumpPad,
    /// Teleporter (`NAV_AREA_TELEPORT` / `trigger_teleport`).
    Teleport,
    /// Vertical ladder (`NAV_AREA_LADDER`).
    Ladder,
}

/// Classify an off-mesh transition from its entry `start`, exit `end`, and `NAV_AREA_*` flags.
#[must_use]
pub fn classify_offmesh_link(start: Vec3, end: Vec3, area_flags: u32) -> OffMeshMoveKind {
    if (area_flags & NAV_AREA_LADDER) != 0 {
        return OffMeshMoveKind::Ladder;
    }
    if (area_flags & NAV_AREA_TELEPORT) != 0 {
        return OffMeshMoveKind::Teleport;
    }
    if (area_flags & NAV_AREA_JUMP_PAD) != 0 {
        return OffMeshMoveKind::JumpPad;
    }
    if (area_flags & NAV_AREA_PRONE) != 0 {
        return OffMeshMoveKind::ProneTunnel;
    }
    let delta = end - start;
    let horiz = delta.truncate().length();
    let dz = delta.z;
    if (area_flags & NAV_AREA_DROP) != 0 || dz < -40.0 {
        return OffMeshMoveKind::LedgeDrop;
    }
    if (dz > 44.0 && dz <= 68.0) || ((area_flags & NAV_AREA_CROUCH) != 0 && dz > 18.0) {
        return OffMeshMoveKind::CrouchJump;
    }
    if horiz > 148.0 && dz >= -36.0 {
        return OffMeshMoveKind::SprintJump;
    }
    OffMeshMoveKind::Jump
}

/// Per-tick input fed into [`OffMeshTraversalState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OffMeshStepInput {
    pub dt_ms: u32,
    pub origin: Vec3,
    pub velocity: Vec3,
    pub is_prone: bool,
    pub sprint_time_ms: i32,
    pub link_id: usize,
    pub start: Vec3,
    pub end: Vec3,
    pub area_flags: u32,
    pub current_yaw: f32,
}

/// Per-tick `UserCmd` control overrides emitted by [`OffMeshTraversalState::step`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OffMeshStepOutput {
    pub kind: Option<OffMeshMoveKind>,
    pub forward_move: i8,
    pub up_move: i8,
    pub sprint: bool,
    pub toggle_prone: bool,
    /// `true` while airborne on a jump pad or traversing a teleporter so stuck-recovery pauses.
    pub pause_stuck: bool,
    /// `true` when a teleporter discontinuity jumped the bot directly to `end`.
    pub teleport_completed: bool,
}

/// Stateful executor for `ENAV1` / `.way` off-mesh links (jump, sprint-jump, crouch-jump,
/// ledge-drop, prone tunnel, jump pad, and teleporter).
#[derive(Debug, Clone, Copy, Default)]
pub struct OffMeshTraversalState {
    active_link_id: Option<usize>,
    jumped: bool,
    airborne_ms: u32,
    prone_cooldown_ms: u32,
    prev_origin: Option<Vec3>,
}

impl OffMeshTraversalState {
    /// Create a fresh off-mesh executor.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active_link_id: None,
            jumped: false,
            airborne_ms: 0,
            prone_cooldown_ms: 0,
            prev_origin: None,
        }
    }

    /// Reset transient jump/teleport/prone timers.
    pub fn reset(&mut self) {
        self.active_link_id = None;
        self.jumped = false;
        self.airborne_ms = 0;
        self.prone_cooldown_ms = 0;
        self.prev_origin = None;
    }

    /// Tick down prone toggle cooldown even when not on an off-mesh link (for prone ducts).
    pub fn tick_cooldowns(&mut self, dt_ms: u32) {
        self.prone_cooldown_ms = self.prone_cooldown_ms.saturating_sub(dt_ms);
    }

    /// Request a rising-edge prone stance toggle (`WBUTTON_PRONE`) respecting
    /// [`PRONE_TOGGLE_COOLDOWN_MS`] so stance never oscillates.
    pub fn request_prone_toggle(&mut self) -> bool {
        if self.prone_cooldown_ms > 0 {
            return false;
        }
        self.prone_cooldown_ms = PRONE_TOGGLE_COOLDOWN_MS;
        true
    }

    /// Advance off-mesh execution by one tick for `input`.
    pub fn step(&mut self, input: &OffMeshStepInput) -> OffMeshStepOutput {
        self.prone_cooldown_ms = self.prone_cooldown_ms.saturating_sub(input.dt_ms);
        if self.active_link_id != Some(input.link_id) {
            self.active_link_id = Some(input.link_id);
            self.jumped = false;
            self.airborne_ms = 0;
            self.prev_origin = Some(input.origin);
        }

        let kind = classify_offmesh_link(input.start, input.end, input.area_flags);
        let prev = self
            .prev_origin
            .replace(input.origin)
            .unwrap_or(input.origin);
        let dist_to_start_xy = input.origin.truncate().distance(input.start.truncate());
        let dist_to_end = input.origin.distance(input.end);
        let (_, link_yaw) = look_angles_to(input.origin, input.end);
        let yaw_aligned = shortest_deg_delta(input.current_yaw, link_yaw).abs() <= 35.0;

        let mut out = OffMeshStepOutput {
            kind: Some(kind),
            forward_move: 127,
            up_move: 0,
            sprint: false,
            toggle_prone: false,
            pause_stuck: false,
            teleport_completed: false,
        };

        match kind {
            OffMeshMoveKind::Ladder => {
                // Handled by `LadderTraversalState`.
            }
            OffMeshMoveKind::Jump => {
                if !self.jumped && dist_to_start_xy <= 48.0 && yaw_aligned {
                    out.up_move = 127;
                    self.jumped = true;
                    self.airborne_ms = 0;
                } else if self.jumped {
                    self.airborne_ms = self.airborne_ms.saturating_add(input.dt_ms);
                    // Release jump button after takeoff so `PMF_JUMP_HELD` clears for next hop.
                    if self.airborne_ms >= 650 && input.velocity.z.abs() < 12.0 {
                        self.jumped = false;
                    }
                }
            }
            OffMeshMoveKind::SprintJump => {
                out.sprint = input.sprint_time_ms > 400;
                if !self.jumped && dist_to_start_xy <= 52.0 && yaw_aligned {
                    out.up_move = 127;
                    self.jumped = true;
                    self.airborne_ms = 0;
                } else if self.jumped {
                    self.airborne_ms = self.airborne_ms.saturating_add(input.dt_ms);
                    if self.airborne_ms >= 800 && input.velocity.z.abs() < 12.0 {
                        self.jumped = false;
                    }
                }
            }
            OffMeshMoveKind::CrouchJump => {
                if !self.jumped && dist_to_start_xy <= 48.0 && yaw_aligned {
                    // Tick 0: press jump to launch off the ground.
                    out.up_move = 127;
                    self.jumped = true;
                    self.airborne_ms = 0;
                } else if self.jumped {
                    self.airborne_ms = self.airborne_ms.saturating_add(input.dt_ms);
                    // Hold crouch mid-air to tuck legs onto the elevated ledge (56-62u).
                    if self.airborne_ms < 750 {
                        out.up_move = -127;
                    } else if input.velocity.z.abs() < 12.0 {
                        self.jumped = false;
                    }
                }
            }
            OffMeshMoveKind::LedgeDrop => {
                // Smoothly walk off the ledge without jumping so fall damage stays minimal.
                out.up_move = 0;
                out.sprint = false;
            }
            OffMeshMoveKind::ProneTunnel => {
                out.sprint = false;
                if !input.is_prone && self.request_prone_toggle() {
                    out.toggle_prone = true;
                }
            }
            OffMeshMoveKind::JumpPad => {
                // Run into trigger pad; once launched airborne, air-steer smoothly to `end`.
                out.pause_stuck = input.velocity.z > 80.0 || input.velocity.z < -80.0;
                out.up_move = 0;
            }
            OffMeshMoveKind::Teleport => {
                // Detect instant teleporter discontinuity and advance waypoint immediately.
                let jumped_far = prev.distance(input.origin) > 128.0 && dist_to_end <= 128.0;
                if jumped_far || dist_to_end <= 48.0 {
                    out.teleport_completed = true;
                }
                out.pause_stuck = dist_to_start_xy <= 48.0;
            }
        }

        out
    }
}
