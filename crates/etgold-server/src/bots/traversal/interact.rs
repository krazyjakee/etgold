//! Interactive world controllers for Classic W:ET `func_button` switches, manual/team doors,
//! crouch/prone ducts, and blocking breakable obstacles (`func_explosive` glass, wood, grates).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

use etgold_bsp::{NAV_AREA_CROUCH, NAV_AREA_PRONE};
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_COLT, WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER, WP_MP34, WP_MP40,
    WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};
use glam::Vec3;

use super::mover::within_aim_tolerance;
use crate::bots::combat::OwnedWeaponAmmo;
use crate::bots::lifecycle::BotClass;
use crate::bots::locomotion::{DOOR_ACTIVATE_RADIUS, look_angles_to, weapon_can_fire_underwater};
use crate::bots::path::BotTeam;

/// Reach distance (Quake units) to press a `+activate` `func_button` / `SWITCH`.
pub const SWITCH_ACTIVATE_RADIUS: f32 = 76.0;

/// Maximum engagement distance (Quake units) to shoot a damage-triggered `func_button`.
pub const SWITCH_SHOOT_RADIUS: f32 = 280.0;

/// Maximum angular error (degrees) allowed before firing or pressing `+activate` on a switch face.
pub const SWITCH_AIM_TOLERANCE_DEG: f32 = 14.0;

/// Verification window (ms) after activating a switch before retrying if state has not changed.
pub const SWITCH_VERIFY_WAIT_MS: i32 = 450;

/// Maximum activation attempts before releasing a switch goal cleanly.
pub const SWITCH_MAX_RETRIES: u8 = 4;

/// Distance (Quake units) at which a bot prefers melee knife over bullets to smash a breakable.
pub const BREAKABLE_MELEE_RANGE: f32 = 72.0;

/// Maximum distance (Quake units) ahead along the active path segment to detect a blocking
/// breakable (`func_explosive` glass, wood, grate).
pub const BREAKABLE_DETECT_RANGE: f32 = 220.0;

/// Maximum duration (ms) stuck-recovery pauses while actively clearing a blocking breakable.
pub const BREAKABLE_CLEAR_TIMEOUT_MS: u32 = 4_000;

/// Half-width inflation (Quake units) applied to breakable AABBs when testing segment overlap so
/// narrow window frames or grates blocking a 36u-wide player hull are reliably detected.
const BREAKABLE_HULL_INFLATE: Vec3 = Vec3::new(16.0, 16.0, 16.0);

/// Activation mechanism of a Classic `func_button` / `SWITCH`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SwitchKind {
    /// Standard `+activate` (`BUTTON_ACTIVATE`) pressable button/lever.
    #[default]
    Activate,
    /// Damage-triggered (`health > 0`) button activated by shooting its face.
    Shootable,
}

/// Static geometry and trigger configuration of a target switch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwitchSpec {
    pub goal_id: u64,
    /// World-space stand/approach point in front of the switch.
    pub approach_pos: Vec3,
    /// Exact world-space point on the switch face to aim directly at.
    pub face_pos: Vec3,
    pub kind: SwitchKind,
}

/// Current phase of [`SwitchInteractionController`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SwitchPhase {
    #[default]
    Idle,
    Approaching,
    Aiming,
    Activating,
    Verifying {
        activated_at_ms: i32,
        attempts: u8,
    },
    Completed,
    Failed,
}

/// Per-tick world observation fed into [`SwitchInteractionController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwitchObservation {
    pub now_ms: i32,
    pub bot_origin: Vec3,
    pub eye_height: f32,
    pub view_angles: Vec3,
    pub water_level: i32,
    pub weapon: u8,
    /// `true` once the server/observer confirms the switch toggled (e.g. button depressed,
    /// `ready == false`, or linked door/crane/lift began moving).
    pub state_changed: bool,
}

/// Output emitted by [`SwitchInteractionController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwitchStepOutput {
    pub phase: SwitchPhase,
    pub move_target: Option<Vec3>,
    pub aim_target: Option<Vec3>,
    pub press_activate: bool,
    pub fire_weapon: bool,
    /// `true` while aiming/activating/verifying so stuck-recovery pauses cleanly.
    pub pause_stuck_detection: bool,
    /// `true` when the switch goal has finished (verified state change or exhausted retries).
    pub release_goal: bool,
}

/// Stateful controller for navigating to `func_button` / `SWITCH` goals, aiming directly at the
/// switch face, pressing `+activate` or firing at shootable switches, and verifying state change
/// before releasing the goal.
#[derive(Debug, Clone, Copy, Default)]
pub struct SwitchInteractionController {
    spec: Option<SwitchSpec>,
    phase: SwitchPhase,
    attempts: u8,
    activate_pulse: bool,
}

impl SwitchInteractionController {
    /// Create an idle switch controller.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            spec: None,
            phase: SwitchPhase::Idle,
            attempts: 0,
            activate_pulse: false,
        }
    }

    /// Current switch interaction phase.
    #[inline]
    #[must_use]
    pub const fn phase(&self) -> SwitchPhase {
        self.phase
    }

    /// Active switch goal ID, if any.
    #[inline]
    #[must_use]
    pub fn active_goal_id(&self) -> Option<u64> {
        self.spec.map(|s| s.goal_id)
    }

    /// Begin interacting with `spec` (no-op if already tracking the same active `goal_id`).
    pub fn begin(&mut self, spec: SwitchSpec) {
        if self.spec.is_some_and(|s| s.goal_id == spec.goal_id)
            && !matches!(
                self.phase,
                SwitchPhase::Idle | SwitchPhase::Completed | SwitchPhase::Failed
            )
        {
            self.spec = Some(spec);
            return;
        }
        self.spec = Some(spec);
        self.phase = SwitchPhase::Approaching;
        self.attempts = 0;
        self.activate_pulse = false;
    }

    /// Reset to [`SwitchPhase::Idle`].
    pub fn reset(&mut self) {
        self.spec = None;
        self.phase = SwitchPhase::Idle;
        self.attempts = 0;
        self.activate_pulse = false;
    }

    /// Advance switch interaction by one tick.
    pub fn step(&mut self, obs: &SwitchObservation) -> SwitchStepOutput {
        let Some(spec) = self.spec else {
            return SwitchStepOutput {
                phase: self.phase,
                move_target: None,
                aim_target: None,
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: false,
                release_goal: false,
            };
        };

        if matches!(self.phase, SwitchPhase::Completed | SwitchPhase::Failed) {
            return SwitchStepOutput {
                phase: self.phase,
                move_target: None,
                aim_target: None,
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: false,
                release_goal: true,
            };
        }

        if obs.state_changed && self.attempts > 0 {
            self.phase = SwitchPhase::Completed;
            return SwitchStepOutput {
                phase: self.phase,
                move_target: None,
                aim_target: None,
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: false,
                release_goal: true,
            };
        }

        let reach = match spec.kind {
            SwitchKind::Activate => SWITCH_ACTIVATE_RADIUS,
            SwitchKind::Shootable => SWITCH_SHOOT_RADIUS,
        };
        let dist = obs.bot_origin.distance(spec.face_pos);
        if dist > reach {
            self.phase = SwitchPhase::Approaching;
            self.activate_pulse = false;
            return SwitchStepOutput {
                phase: self.phase,
                move_target: Some(spec.approach_pos),
                aim_target: (dist <= reach * 1.5).then_some(spec.face_pos),
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: false,
                release_goal: false,
            };
        }

        // Within reach: verify we are looking directly at the switch face before triggering.
        let eye = obs.bot_origin + Vec3::new(0.0, 0.0, obs.eye_height);
        let (target_pitch, target_yaw) = look_angles_to(eye, spec.face_pos);
        let aligned = within_aim_tolerance(
            obs.view_angles.x,
            obs.view_angles.y,
            target_pitch,
            target_yaw,
            SWITCH_AIM_TOLERANCE_DEG,
        );

        if let SwitchPhase::Verifying {
            activated_at_ms,
            attempts,
        } = self.phase
        {
            if obs.state_changed {
                self.phase = SwitchPhase::Completed;
                return SwitchStepOutput {
                    phase: self.phase,
                    move_target: None,
                    aim_target: None,
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: false,
                    release_goal: true,
                };
            }
            if obs.now_ms.saturating_sub(activated_at_ms) < SWITCH_VERIFY_WAIT_MS {
                return SwitchStepOutput {
                    phase: self.phase,
                    move_target: None,
                    aim_target: Some(spec.face_pos),
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: true,
                    release_goal: false,
                };
            }
            if attempts >= SWITCH_MAX_RETRIES {
                self.phase = SwitchPhase::Failed;
                return SwitchStepOutput {
                    phase: self.phase,
                    move_target: None,
                    aim_target: None,
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: false,
                    release_goal: true,
                };
            }
            // Retry activation if state did not flip within the verification window.
            self.phase = SwitchPhase::Aiming;
        }

        if !aligned {
            self.phase = SwitchPhase::Aiming;
            return SwitchStepOutput {
                phase: self.phase,
                move_target: None,
                aim_target: Some(spec.face_pos),
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: true,
                release_goal: false,
            };
        }

        // Aligned with switch face -> fire or pulse `+activate`.
        self.phase = SwitchPhase::Activating;
        match spec.kind {
            SwitchKind::Activate => {
                self.activate_pulse = !self.activate_pulse;
                let press = self.activate_pulse;
                if press {
                    self.attempts = self.attempts.saturating_add(1);
                    self.phase = SwitchPhase::Verifying {
                        activated_at_ms: obs.now_ms,
                        attempts: self.attempts,
                    };
                }
                SwitchStepOutput {
                    phase: self.phase,
                    move_target: None,
                    aim_target: Some(spec.face_pos),
                    press_activate: press,
                    fire_weapon: false,
                    pause_stuck_detection: true,
                    release_goal: false,
                }
            }
            SwitchKind::Shootable => {
                let can_fire = obs.water_level < 3 || weapon_can_fire_underwater(obs.weapon);
                if can_fire {
                    self.attempts = self.attempts.saturating_add(1);
                    self.phase = SwitchPhase::Verifying {
                        activated_at_ms: obs.now_ms,
                        attempts: self.attempts,
                    };
                }
                SwitchStepOutput {
                    phase: self.phase,
                    move_target: None,
                    aim_target: Some(spec.face_pos),
                    press_activate: false,
                    fire_weapon: can_fire,
                    pause_stuck_detection: true,
                    release_goal: false,
                }
            }
        }
    }
}

/// Access & trigger metadata for an interactive Classic `func_door` / `func_door_rotating`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DoorAccessSpec {
    pub pos: Vec3,
    /// `true` when the door requires explicit `+activate` rather than touch-open.
    pub manual_activate: bool,
    /// Owning team for team-only doors (`None` = open to all teams).
    pub team_owner: Option<BotTeam>,
    /// `true` when a disguised enemy Covert Ops may open this team door (W:ET default).
    pub allow_disguised_covert: bool,
    /// `true` if the door is already open / non-solid.
    pub is_open: bool,
}

/// Decision returned by [`evaluate_door_interaction`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DoorInteractionDecision {
    /// Door is already open or non-blocking.
    AlreadyOpen,
    /// Bot is authorized and should aim at the door and pulse `+activate`.
    Activate {
        aim_point: Vec3,
        press_activate: bool,
        pause_stuck: bool,
    },
    /// Bot is authorized for a touch-open door and can walk straight through.
    PassThrough,
    /// Door is team-locked against this bot (not owner team and not a disguised Covert Ops).
    BlockedTeamOnly,
}

/// Evaluate whether a bot can pass or open a manual / team-only door.
#[must_use]
pub fn evaluate_door_interaction(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    disguised_covert: bool,
    door: &DoorAccessSpec,
    pulse_on: bool,
) -> DoorInteractionDecision {
    if door.is_open {
        return DoorInteractionDecision::AlreadyOpen;
    }
    if let Some(owner) = door.team_owner {
        let same_team = owner == bot_team;
        let disguised_allowed = door.allow_disguised_covert
            && bot_class == BotClass::CovertOps
            && disguised_covert
            && matches!(
                (bot_team, owner),
                (BotTeam::Axis, BotTeam::Allies) | (BotTeam::Allies, BotTeam::Axis)
            );
        if !same_team && !disguised_allowed {
            return DoorInteractionDecision::BlockedTeamOnly;
        }
    }

    let in_reach = bot_origin.is_finite()
        && door.pos.is_finite()
        && bot_origin.distance(door.pos) <= DOOR_ACTIVATE_RADIUS;
    if door.manual_activate && in_reach {
        DoorInteractionDecision::Activate {
            aim_point: door.pos,
            press_activate: pulse_on,
            pause_stuck: true,
        }
    } else if in_reach {
        // Touch-open or team door within reach: pulsing `+activate` is harmless and covers
        // rotating doors that need a use trigger.
        DoorInteractionDecision::Activate {
            aim_point: door.pos,
            press_activate: pulse_on,
            pause_stuck: false,
        }
    } else {
        DoorInteractionDecision::PassThrough
    }
}

/// Desired stance for traversing a low-headroom duct/vent area.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum DuctPosture {
    #[default]
    Standing,
    Crouched,
    Prone,
}

/// Derive required duct/vent posture from `ENAV1` `NAV_AREA_*` flags.
#[inline]
#[must_use]
pub const fn duct_posture_for_area_flags(area_flags: u32) -> DuctPosture {
    if (area_flags & NAV_AREA_PRONE) != 0 {
        DuctPosture::Prone
    } else if (area_flags & NAV_AREA_CROUCH) != 0 {
        DuctPosture::Crouched
    } else {
        DuctPosture::Standing
    }
}

/// Live breakable brush obstacle (`func_explosive` glass, wood crate, grate) obstructing a path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BreakableObstacle {
    /// Stable brush identifier (inline model index or entity number).
    pub id: i32,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub aim_point: Vec3,
    pub solid: bool,
}

impl BreakableObstacle {
    /// Build a breakable obstacle from a world-space AABB, computing a centered aim point.
    #[must_use]
    pub fn from_aabb(id: i32, mins: Vec3, maxs: Vec3, solid: bool) -> Self {
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
        Self {
            id,
            mins: lo,
            maxs: hi,
            aim_point: (lo + hi) * 0.5,
            solid,
        }
    }
}

/// Slab intersection test between 3D line segment `start -> end` and axial box `[mins, maxs]`.
/// Returns `Some(t)` (`0.0..=1.0`) at the earliest entry parameter if the segment intersects.
#[must_use]
pub fn segment_intersects_aabb_3d(start: Vec3, end: Vec3, mins: Vec3, maxs: Vec3) -> Option<f32> {
    if !(start.is_finite() && end.is_finite() && mins.is_finite() && maxs.is_finite()) {
        return None;
    }
    let lo = mins.min(maxs);
    let hi = mins.max(maxs);
    let d = end - start;
    let mut tmin = 0.0_f32;
    let mut tmax = 1.0_f32;

    for axis in 0..3 {
        let (s, da, bmin, bmax) = match axis {
            0 => (start.x, d.x, lo.x, hi.x),
            1 => (start.y, d.y, lo.y, hi.y),
            _ => (start.z, d.z, lo.z, hi.z),
        };
        if da.abs() < 1e-6 {
            if s < bmin || s > bmax {
                return None;
            }
        } else {
            let inv = 1.0 / da;
            let t1 = (bmin - s) * inv;
            let t2 = (bmax - s) * inv;
            tmin = tmin.max(t1.min(t2));
            tmax = tmax.min(t1.max(t2));
            if tmin > tmax {
                return None;
            }
        }
    }

    (tmax >= 0.0 && tmin <= 1.0).then_some(tmin.clamp(0.0, 1.0))
}

/// Detect the nearest solid breakable obstacle intersecting the bot's active path segment
/// (`origin -> current_waypoint`, with optional lookahead to `next_waypoint`) within
/// [`BREAKABLE_DETECT_RANGE`].
#[must_use]
pub fn detect_blocking_breakable(
    origin: Vec3,
    current_waypoint: Vec3,
    next_waypoint: Option<Vec3>,
    breakables: &[BreakableObstacle],
) -> Option<BreakableObstacle> {
    if !origin.is_finite() || !current_waypoint.is_finite() || breakables.is_empty() {
        return None;
    }

    let eye_offset = Vec3::new(0.0, 0.0, 24.0);
    let seg_start = origin + eye_offset;
    let to_wp = current_waypoint - origin;
    let wp_dist = to_wp.length();
    let seg_end = if wp_dist > BREAKABLE_DETECT_RANGE {
        origin + (to_wp / wp_dist) * BREAKABLE_DETECT_RANGE + eye_offset
    } else {
        current_waypoint + eye_offset
    };

    let mut best: Option<(f32, BreakableObstacle)> = None;
    for &br in breakables {
        if !br.solid {
            continue;
        }
        let dist = origin.distance(br.aim_point);
        if dist > BREAKABLE_DETECT_RANGE + 48.0 {
            continue;
        }
        let inf_min = br.mins - BREAKABLE_HULL_INFLATE;
        let inf_max = br.maxs + BREAKABLE_HULL_INFLATE;
        let hit_primary = segment_intersects_aabb_3d(seg_start, seg_end, inf_min, inf_max);
        let hit_next = if hit_primary.is_none()
            && wp_dist < BREAKABLE_DETECT_RANGE * 0.7
            && let Some(nwp) = next_waypoint
            && nwp.is_finite()
        {
            segment_intersects_aabb_3d(
                current_waypoint + eye_offset,
                nwp + eye_offset,
                inf_min,
                inf_max,
            )
            .map(|t| 1.0 + t)
        } else {
            None
        };
        if let Some(order) = hit_primary.or(hit_next) {
            let score = order * 100.0 + dist * 0.1;
            if best.is_none_or(|(prev, _)| score < prev) {
                best = Some((score, br));
            }
        }
    }

    best.map(|(_, br)| br)
}

/// Select the best weapon from `inventory` to break through blocking glass, wood, or grates:
/// - Knife (`WP_KNIFE` / `WP_KNIFE_KABAR`) at melee range (`<= BREAKABLE_MELEE_RANGE`) or when
///   submerged (`water_level >= 3`).
/// - Otherwise pistol or SMG with remaining ammo (never wasting heavy explosives/mortars/grenades).
#[must_use]
pub fn select_breakable_weapon(
    distance: f32,
    water_level: i32,
    current_weapon: u8,
    inventory: &[OwnedWeaponAmmo],
) -> u8 {
    let owned_knife = inventory
        .iter()
        .find(|item| matches!(i32::from(item.weapon_id), WP_KNIFE | WP_KNIFE_KABAR))
        .map(|item| item.weapon_id);

    if water_level >= 3 || distance <= BREAKABLE_MELEE_RANGE {
        return owned_knife.unwrap_or(WP_KNIFE as u8);
    }

    let is_light_ballistic = |wid: u8| -> bool {
        matches!(
            i32::from(wid),
            WP_LUGER
                | WP_COLT
                | WP_SILENCER
                | WP_SILENCED_COLT
                | WP_AKIMBO_LUGER
                | WP_AKIMBO_COLT
                | WP_MP40
                | WP_THOMPSON
                | WP_STEN
                | WP_MP34
        )
    };

    // Keep currently equipped pistol/SMG if it has ammo to avoid unnecessary weapon-switch delay.
    if is_light_ballistic(current_weapon)
        && inventory
            .iter()
            .any(|i| i.weapon_id == current_weapon && i.clip + i.reserve > 0)
    {
        return current_weapon;
    }

    // Prefer pistol first (fast switch, conserves primary SMG mag), then SMG, then knife.
    let pistol_order = [
        WP_LUGER,
        WP_COLT,
        WP_SILENCER,
        WP_SILENCED_COLT,
        WP_AKIMBO_LUGER,
        WP_AKIMBO_COLT,
    ];
    for wid in pistol_order {
        if inventory
            .iter()
            .any(|i| i32::from(i.weapon_id) == wid && i.clip + i.reserve > 0)
        {
            return wid as u8;
        }
    }

    let smg_order = [WP_MP40, WP_THOMPSON, WP_STEN, WP_MP34];
    for wid in smg_order {
        if inventory
            .iter()
            .any(|i| i32::from(i.weapon_id) == wid && i.clip + i.reserve > 0)
        {
            return wid as u8;
        }
    }

    owned_knife.unwrap_or(WP_KNIFE as u8)
}

/// Per-bot timer tracking an active breakable-clearing engagement so stuck-recovery pauses while
/// shooting/meleeing through glass/grates and resumes cleanly once cleared (or timed out).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BreakableClearState {
    active_breakable_id: Option<i32>,
    elapsed_ms: u32,
}

impl BreakableClearState {
    /// Create a fresh breakable clearing tracker.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active_breakable_id: None,
            elapsed_ms: 0,
        }
    }

    /// Reset active breakable clearing state.
    pub fn reset(&mut self) {
        self.active_breakable_id = None;
        self.elapsed_ms = 0;
    }

    /// Update state with the currently targeted breakable ID (if any) and step delta `dt_ms`.
    /// Returns `true` when stuck-recovery escalation should be paused while clearing this barrier.
    pub fn update(&mut self, breakable_id: Option<i32>, dt_ms: u32) -> bool {
        let Some(id) = breakable_id else {
            self.reset();
            return false;
        };
        if self.active_breakable_id != Some(id) {
            self.active_breakable_id = Some(id);
            self.elapsed_ms = 0;
        } else {
            self.elapsed_ms = self.elapsed_ms.saturating_add(dt_ms);
        }
        self.elapsed_ms < BREAKABLE_CLEAR_TIMEOUT_MS
    }

    /// Elapsed clearing time (ms) against the current breakable.
    #[inline]
    #[must_use]
    pub const fn elapsed_ms(&self) -> u32 {
        self.elapsed_ms
    }
}
