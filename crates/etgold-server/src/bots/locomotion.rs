//! Physics-true [`UserCmd`] synthesis, posture/medium traversal, local obstacle avoidance, and
//! tiered stuck recovery for native `etgold-server` bots.
//!
//! All coordinates are native id Tech 3 **right-handed Z-up** (`glam::Vec3`), and all produced
//! [`UserCmd`] inputs feed directly into standard `etgold_physics::pmove` — never teleporting or
//! bypassing collision.

use etgold_bsp::{
    NAV_AREA_DOORWAY, NAV_AREA_DROP, NAV_AREA_JUMP_PAD, NAV_AREA_LADDER, NAV_AREA_PRONE,
    NAV_AREA_TELEPORT, NAV_AREA_WALKABLE, NAV_AREA_WATER,
};
use etgold_net::{UserCmd, buttons};
use etgold_physics::weapon::ATTRIBUT_FIRE_UNDERWATER;
use etgold_physics::{HOLDBREATHTIME, MAX_SPRINT_TIME, shortest_deg_delta, weapon_entry};
use glam::{Vec2, Vec3};

use super::path::{NavPath, NavWaypoint};
use super::traversal::{
    BotTraversalState, DuctPosture, LadderPhase, LadderStepInput, LadderStepOutput,
    OffMeshStepInput, WaterNavMode, WaterStepInput, duct_posture_for_area_flags,
};

/// Waypoint arrival radius in XY (Quake units) for normal ground waypoints.
pub const WAYPOINT_REACH_RADIUS: f32 = 28.0;

/// Waypoint arrival radius in 3D (Quake units) for vertical / off-mesh transitions (ladders/drops).
pub const OFFMESH_REACH_RADIUS: f32 = 34.0;

/// Minimum stamina (`STAT_SPRINTTIME` ms) reserved for combat before pausing non-urgent sprinting.
pub const SPRINT_STOP_STAMINA_MS: i32 = 4_000;

/// Stamina threshold (`STAT_SPRINTTIME` ms) at which open-ground sprinting resumes (hysteresis).
pub const SPRINT_RESUME_STAMINA_MS: i32 = 8_000;

/// Remaining breath (`STAT_AIRLEFT` ms) below which a submerged bot prioritizes surfacing.
pub const WATER_SURFACE_AIR_THRESHOLD_MS: i32 = 5_000;

/// Maximum reach distance (Quake units) to pulse `+activate` on a doorway / `func_door`.
pub const DOOR_ACTIVATE_RADIUS: f32 = 96.0;

/// Displacement (Quake units) considered meaningful forward progress by stuck detection
/// (horizontal only unless climbing a ladder or swimming).
const STUCK_PROGRESS_EPS: f32 = 12.0;

/// Minimum interval (ms) between partial-path continuation queries for one bot.
pub const PARTIAL_CONTINUE_INTERVAL_MS: i32 = 1_000;

/// Elapsed stalled time (ms) before entering Tier-1 jump/strafe unblock recovery.
pub const STUCK_TIER1_MS: u32 = 700;

/// Elapsed stalled time (ms) before entering Tier-2 repath recovery.
pub const STUCK_TIER2_MS: u32 = 1_800;

/// Elapsed stalled time (ms) before entering Tier-3 `/kill` fallback (when enabled).
pub const STUCK_TIER3_KILL_MS: u32 = 6_000;

/// Minimum Omni-Bot difficulty tier (`0` = Novice).
pub const MIN_BOT_DIFFICULTY_TIER: i32 = 0;

/// Maximum Omni-Bot difficulty tier (`6` = Insane).
pub const MAX_BOT_DIFFICULTY_TIER: i32 = 6;

/// Full Omni-Bot `0..=6` difficulty tier controlling steering, reaction latency, aim tracking
/// inertia, error cones, burst discipline, FOV, and target memory span.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BotDifficulty {
    /// Tier 0: beginner — slow reaction, wide spread, narrow FOV, basic movement.
    Novice = 0,
    /// Tier 1: casual — relaxed aim tracking and cautious engagement.
    Easy = 1,
    /// Tier 2: standard — balanced human-like awareness and recoil control.
    Normal = 2,
    /// Tier 3 (Omni-Bot default): capable public-server combatant.
    #[default]
    Hard = 3,
    /// Tier 4: experienced player with brisk tracking and disciplined bursts.
    Expert = 4,
    /// Tier 5: veteran/master with sharp memory and tight aim discipline.
    Master = 5,
    /// Tier 6: competitive ceiling — fast reaction, tight error cone, full lead.
    Insane = 6,
}

impl BotDifficulty {
    /// All seven Omni-Bot difficulty tiers in ascending order (`0..=6`).
    pub const ALL: [Self; 7] = [
        Self::Novice,
        Self::Easy,
        Self::Normal,
        Self::Hard,
        Self::Expert,
        Self::Master,
        Self::Insane,
    ];

    /// Clamp an integer cvar value (`0..=6`) into a [`BotDifficulty`].
    #[inline]
    #[must_use]
    pub const fn from_i32(value: i32) -> Self {
        match value {
            ..=0 => Self::Novice,
            1 => Self::Easy,
            2 => Self::Normal,
            3 => Self::Hard,
            4 => Self::Expert,
            5 => Self::Master,
            6.. => Self::Insane,
        }
    }

    /// Numeric Omni-Bot / cvar representation (`0..=6`).
    #[inline]
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    /// Human-readable tier name.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Novice => "Novice",
            Self::Easy => "Easy",
            Self::Normal => "Normal",
            Self::Hard => "Hard",
            Self::Expert => "Expert",
            Self::Master => "Master",
            Self::Insane => "Insane",
        }
    }

    /// Maximum view-angle turn rate (degrees/second) for smooth, human-like steering.
    #[inline]
    #[must_use]
    pub const fn max_turn_deg_per_sec(self) -> f32 {
        match self {
            Self::Novice => 170.0,
            Self::Easy => 225.0,
            Self::Normal => 295.0,
            Self::Hard => 375.0,
            Self::Expert => 450.0,
            Self::Master => 515.0,
            Self::Insane => 580.0,
        }
    }

    /// Minimum open-ground distance (Quake units) before this difficulty triggers sprint.
    #[inline]
    #[must_use]
    pub const fn sprint_min_distance(self) -> f32 {
        match self {
            Self::Novice => 384.0,
            Self::Easy => 320.0,
            Self::Normal => 240.0,
            Self::Hard => 180.0,
            Self::Expert => 144.0,
            Self::Master => 128.0,
            Self::Insane => 112.0,
        }
    }
}

/// Server-wide difficulty mode supporting Omni-Bot's `-1` (per-bot randomized/profile difficulty)
/// as well as fixed tiers `0..=6`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BotDifficultyMode {
    /// `-1`: each bot resolves its own tier from its profile skill range or deterministic seed.
    PerBotRandom,
    /// `0..=6`: all bots share this base difficulty tier.
    Fixed(BotDifficulty),
}

impl Default for BotDifficultyMode {
    fn default() -> Self {
        Self::Fixed(BotDifficulty::default())
    }
}

impl BotDifficultyMode {
    /// Convert a raw Omni-Bot / cvar integer (`-1` or `0..=6`) into a [`BotDifficultyMode`].
    #[inline]
    #[must_use]
    pub const fn from_i32(raw: i32) -> Self {
        if raw < 0 {
            Self::PerBotRandom
        } else {
            Self::Fixed(BotDifficulty::from_i32(raw))
        }
    }

    /// Numeric Omni-Bot / cvar representation (`-1` or `0..=6`).
    #[inline]
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::PerBotRandom => -1,
            Self::Fixed(diff) => diff.as_i32(),
        }
    }

    /// Resolve a concrete [`BotDifficulty`] for one bot using a deterministic `seed` and optional
    /// profile `[min, max]` difficulty range.
    #[must_use]
    pub const fn resolve_for_bot(
        self,
        seed: u64,
        profile_range: Option<(BotDifficulty, BotDifficulty)>,
    ) -> BotDifficulty {
        match self {
            Self::Fixed(diff) => diff,
            Self::PerBotRandom => {
                let (lo_raw, hi_raw) = match profile_range {
                    Some((a, b)) => {
                        let ai = a.as_i32();
                        let bi = b.as_i32();
                        if ai <= bi { (ai, bi) } else { (bi, ai) }
                    }
                    None => (BotDifficulty::Easy.as_i32(), BotDifficulty::Master.as_i32()),
                };
                let span = (hi_raw - lo_raw + 1) as u64;
                // Deterministic splitmix64 mixing step (no global RNG dependency).
                let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                let offset = (z % span) as i32;
                BotDifficulty::from_i32(lo_raw + offset)
            }
        }
    }
}

/// Independent Omni-Bot combat movement skill (`bot_moveskill`, `0..=4`) controlling strafing,
/// crouch-dodging, sprint-jumping, and explosive/hazard evasion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BotMoveSkill {
    /// `0`: stationary / minimal evasion — no combat strafing or crouch-dodging.
    None = 0,
    /// `1`: basic lateral strafing only.
    Basic = 1,
    /// `2`: brisk strafing plus periodic crouch-dodging in duels.
    Tactical = 2,
    /// `3` (Omni-Bot default): agile counter-strafing, sprint-strafing, and sprint-jumping.
    #[default]
    Agile = 3,
    /// `4`: competitive evasion — rapid strafing, crouch-dodge feints, sprint-jumping, and early
    /// hazard/cover retreat.
    Evasive = 4,
}

impl BotMoveSkill {
    /// All five `bot_moveskill` tiers in ascending order (`0..=4`).
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Basic,
        Self::Tactical,
        Self::Agile,
        Self::Evasive,
    ];

    /// Clamp an integer cvar value (`0..=4`) into a [`BotMoveSkill`].
    #[inline]
    #[must_use]
    pub const fn from_i32(value: i32) -> Self {
        match value {
            ..=0 => Self::None,
            1 => Self::Basic,
            2 => Self::Tactical,
            3 => Self::Agile,
            4.. => Self::Evasive,
        }
    }

    /// Numeric cvar representation (`0..=4`).
    #[inline]
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    /// Derive a sensible default [`BotMoveSkill`] when only a [`BotDifficulty`] is specified.
    #[inline]
    #[must_use]
    pub const fn default_for_difficulty(difficulty: BotDifficulty) -> Self {
        match difficulty {
            BotDifficulty::Novice => Self::None,
            BotDifficulty::Easy => Self::Basic,
            BotDifficulty::Normal => Self::Tactical,
            BotDifficulty::Hard => Self::Agile,
            BotDifficulty::Expert | BotDifficulty::Master | BotDifficulty::Insane => Self::Evasive,
        }
    }

    /// Return calibrated combat-movement parameters for this [`BotMoveSkill`] tier.
    #[inline]
    #[must_use]
    pub const fn profile(self) -> MoveSkillProfile {
        MoveSkillProfile::for_move_skill(self)
    }
}

/// Calibrated combat movement & evasion parameters for one [`BotMoveSkill`] (`0..=4`) tier.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveSkillProfile {
    pub strafe_enabled: bool,
    pub strafe_period_ms: i32,
    pub strafe_speed_scale: f32,
    pub crouch_dodge_enabled: bool,
    pub crouch_dodge_period_ms: i32,
    pub sprint_strafe_enabled: bool,
    pub sprint_jump_enabled: bool,
    pub sprint_jump_period_ms: i32,
    /// Multiplier on hazard clearance/evasion responsiveness (`0.40..=1.25`).
    pub evasion_reaction_scale: f32,
    /// Health threshold at or below which the bot retreats toward cover during combat.
    pub retreat_health_threshold: i32,
}

impl MoveSkillProfile {
    /// Return calibrated combat movement parameters for `move_skill` (`0..=4`).
    #[must_use]
    pub const fn for_move_skill(move_skill: BotMoveSkill) -> Self {
        match move_skill {
            BotMoveSkill::None => Self {
                strafe_enabled: false,
                strafe_period_ms: 0,
                strafe_speed_scale: 0.0,
                crouch_dodge_enabled: false,
                crouch_dodge_period_ms: 0,
                sprint_strafe_enabled: false,
                sprint_jump_enabled: false,
                sprint_jump_period_ms: 0,
                evasion_reaction_scale: 0.40,
                retreat_health_threshold: 20,
            },
            BotMoveSkill::Basic => Self {
                strafe_enabled: true,
                strafe_period_ms: 860,
                strafe_speed_scale: 0.65,
                crouch_dodge_enabled: false,
                crouch_dodge_period_ms: 0,
                sprint_strafe_enabled: false,
                sprint_jump_enabled: false,
                sprint_jump_period_ms: 0,
                evasion_reaction_scale: 0.65,
                retreat_health_threshold: 28,
            },
            BotMoveSkill::Tactical => Self {
                strafe_enabled: true,
                strafe_period_ms: 680,
                strafe_speed_scale: 0.85,
                crouch_dodge_enabled: true,
                crouch_dodge_period_ms: 1_400,
                sprint_strafe_enabled: false,
                sprint_jump_enabled: false,
                sprint_jump_period_ms: 0,
                evasion_reaction_scale: 0.85,
                retreat_health_threshold: 35,
            },
            BotMoveSkill::Agile => Self {
                strafe_enabled: true,
                strafe_period_ms: 520,
                strafe_speed_scale: 1.0,
                crouch_dodge_enabled: true,
                crouch_dodge_period_ms: 1_050,
                sprint_strafe_enabled: true,
                sprint_jump_enabled: true,
                sprint_jump_period_ms: 2_200,
                evasion_reaction_scale: 1.0,
                retreat_health_threshold: 42,
            },
            BotMoveSkill::Evasive => Self {
                strafe_enabled: true,
                strafe_period_ms: 380,
                strafe_speed_scale: 1.0,
                crouch_dodge_enabled: true,
                crouch_dodge_period_ms: 750,
                sprint_strafe_enabled: true,
                sprint_jump_enabled: true,
                sprint_jump_period_ms: 1_500,
                evasion_reaction_scale: 1.25,
                retreat_health_threshold: 50,
            },
        }
    }
}

/// Returns `true` if W:ET weapon `weapon_id` can fire while fully submerged (`water_level == 3`),
/// matching `etgold_physics::weapon::ATTRIBUT_FIRE_UNDERWATER`.
#[inline]
#[must_use]
pub fn weapon_can_fire_underwater(weapon_id: u8) -> bool {
    (weapon_entry(i32::from(weapon_id)).attributes & ATTRIBUT_FIRE_UNDERWATER) != 0
}

/// Local dynamic obstacle detected near a bot during locomotion steering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LocalObstacle {
    /// A proned player blocking the path forward: bot jumps cleanly over them.
    PronePlayer { pos: Vec3, radius: f32 },
    /// A standing/crouched teammate blocking the corridor: bot sidesteps laterally.
    BlockingTeammate { pos: Vec3, radius: f32 },
    /// A breakable `func_explosive` barrier blocking progress: bot aims and fires at `aim_point`.
    BreakableBarrier { pos: Vec3, aim_point: Vec3 },
    /// A closed `func_door` / `func_door_rotating` within reach: bot pulses `+activate`.
    ClosedDoor { pos: Vec3 },
}

/// Current physics & match observation supplied to [`BotLocomotionState::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotLocomotionObservation {
    /// Current server simulation timestamp in milliseconds (copied into `UserCmd::server_time`).
    pub server_time_ms: i32,
    /// Delta duration of this bot step in milliseconds (e.g. `50` at 20 Hz).
    pub dt_ms: u32,
    /// Bot world origin in id Tech 3 Z-up Quake units.
    pub origin: Vec3,
    /// Bot linear velocity in Z-up Quake units/sec.
    pub velocity: Vec3,
    /// Current view angles `[pitch, yaw, roll]` in degrees.
    pub view_angles: Vec3,
    /// `ps.delta_angles` (`[pitch, yaw, roll]` degrees) subtracted before `angle2short`.
    pub delta_angles: Vec3,
    /// Water submersion level (`0 = dry`, `1 = feet`, `2 = waist`, `3 = head submerged`).
    pub water_level: i32,
    /// Remaining breath underwater in ms (`0..=HOLDBREATHTIME`).
    pub air_left_ms: i32,
    /// Current sprint stamina (`STAT_SPRINTTIME`, `0..=MAX_SPRINT_TIME`).
    pub sprint_time_ms: i32,
    /// `true` when attached to a `SURF_LADDER` volume (`PmFlags::LADDER`).
    pub on_ladder: bool,
    /// `true` when currently prone.
    pub is_prone: bool,
    /// Currently equipped W:ET weapon ID (`WP_*`).
    pub weapon: u8,
    /// Rounds left in current clip (`0` triggers reload when reserve > 0 and safe).
    pub ammo_in_clip: i32,
    /// Reserve ammunition for the current weapon.
    pub ammo_reserve: i32,
    /// `true` while engaged in combat (conserves stamina below threshold).
    pub in_combat: bool,
    /// `true` when rushing a revive, defuse, objective, or escaping hazard (overrides stamina
    /// conservation).
    pub urgent: bool,
    /// Remaining post-revive stand-up immobility grace window in ms (pauses stuck detection).
    pub post_revive_grace_ms: u32,
    /// `true` during active match play (`false` during warmup/intermission pauses stuck recovery).
    pub match_active: bool,
}

impl Default for BotLocomotionObservation {
    fn default() -> Self {
        Self {
            server_time_ms: 0,
            dt_ms: 50,
            origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            view_angles: Vec3::ZERO,
            delta_angles: Vec3::ZERO,
            water_level: 0,
            air_left_ms: HOLDBREATHTIME,
            sprint_time_ms: MAX_SPRINT_TIME,
            on_ladder: false,
            is_prone: false,
            weapon: 3, // WP_MP40
            ammo_in_clip: 32,
            ammo_reserve: 64,
            in_combat: false,
            urgent: false,
            post_revive_grace_ms: 0,
            match_active: true,
        }
    }
}

/// Escalating recovery action emitted by [`BotStuckDetector`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StuckRecoveryAction {
    #[default]
    None,
    /// Tier 1: jump and strafe laterally (`-1` = left, `+1` = right) to clear geometry snags.
    JumpAndStrafe { strafe_sign: i8 },
    /// Tier 2: request a fresh navmesh repath from the current position.
    Repath,
    /// Tier 3: prolonged unrecoverable stuck -> issue `/kill` fallback (when enabled).
    KillFallback,
}

/// Progress-based stuck detector with tiered recovery and automatic pause outside active play or
/// during post-revive stand-up grace windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotStuckDetector {
    anchor_pos: Option<Vec3>,
    stalled_ms: u32,
    repath_emitted: bool,
    kill_emitted: bool,
}

impl Default for BotStuckDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl BotStuckDetector {
    /// Create a fresh stuck detector.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            anchor_pos: None,
            stalled_ms: 0,
            repath_emitted: false,
            kill_emitted: false,
        }
    }

    /// Clear stalled timers (on respawn, map change, or new path assignment).
    pub fn reset(&mut self) {
        self.anchor_pos = None;
        self.stalled_ms = 0;
        self.repath_emitted = false;
        self.kill_emitted = false;
    }

    /// Current accumulated stalled duration in milliseconds.
    #[inline]
    #[must_use]
    pub const fn stalled_ms(&self) -> u32 {
        self.stalled_ms
    }

    /// Advance stuck detection by `dt_ms` and return any active recovery action.
    ///
    /// Only horizontal displacement counts as progress unless `vertical_progress` (ladder / water):
    /// the Tier-1 jump itself lifts a wall-pinned bot past [`STUCK_PROGRESS_EPS`], which used to
    /// reset the stall timer every hop so the bot jumped in place forever and never repathed.
    pub fn update(
        &mut self,
        origin: Vec3,
        dt_ms: u32,
        wants_to_move: bool,
        paused: bool,
        allow_kill_fallback: bool,
        vertical_progress: bool,
    ) -> StuckRecoveryAction {
        self.track(
            origin,
            dt_ms,
            wants_to_move && !paused,
            allow_kill_fallback,
            vertical_progress,
            None,
        )
    }

    fn track(
        &mut self,
        origin: Vec3,
        dt_ms: u32,
        active: bool,
        allow_kill_fallback: bool,
        vertical_progress: bool,
        ground_target: Option<Vec2>,
    ) -> StuckRecoveryAction {
        if !active || !origin.is_finite() {
            self.reset();
            return StuckRecoveryAction::None;
        }

        let anchor = match self.anchor_pos {
            Some(a) => a,
            None => {
                self.anchor_pos = Some(origin);
                self.stalled_ms = 0;
                return StuckRecoveryAction::None;
            }
        };

        // Measure both positions against the same waypoint, even after a replan.
        // Strafing along a wall and returning to the same spot cannot earn progress twice.
        let progressed = if let Some(target) = ground_target {
            origin.truncate().distance(target) + STUCK_PROGRESS_EPS
                <= anchor.truncate().distance(target)
        } else {
            let mut delta = origin - anchor;
            if !vertical_progress {
                delta.z = 0.0;
            }
            delta.length_squared() >= STUCK_PROGRESS_EPS * STUCK_PROGRESS_EPS
        };
        if progressed {
            self.anchor_pos = Some(origin);
            self.stalled_ms = 0;
            self.repath_emitted = false;
            self.kill_emitted = false;
            return StuckRecoveryAction::None;
        }

        self.stalled_ms = self.stalled_ms.saturating_add(dt_ms);

        if allow_kill_fallback && self.stalled_ms >= STUCK_TIER3_KILL_MS && !self.kill_emitted {
            self.kill_emitted = true;
            return StuckRecoveryAction::KillFallback;
        }
        if self.stalled_ms >= STUCK_TIER2_MS && !self.repath_emitted {
            self.repath_emitted = true;
            return StuckRecoveryAction::Repath;
        }
        if self.stalled_ms >= STUCK_TIER1_MS {
            let phase = (self.stalled_ms / 400) & 1;
            let strafe_sign = if phase == 0 { 1 } else { -1 };
            return StuckRecoveryAction::JumpAndStrafe { strafe_sign };
        }
        StuckRecoveryAction::None
    }
}

/// Output of one locomotion synthesis tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocomotionStepResult {
    /// Synthesized Protocol 84 [`UserCmd`] ready for `bg_pmove`.
    pub cmd: UserCmd,
    /// Active stuck-recovery action for this tick.
    pub stuck_action: StuckRecoveryAction,
    /// `true` when the caller should re-run A* pathfinding.
    pub repath_requested: bool,
    /// `true` when the bot reached the final waypoint of its current path.
    pub reached_goal: bool,
}

/// Per-bot locomotion, path-following, sprint-hysteresis, traversal, and stuck-recovery state.
#[derive(Debug, Clone)]
pub struct BotLocomotionState {
    path: Option<NavPath>,
    waypoint_index: usize,
    smoothed_angles: Vec3,
    angles_initialized: bool,
    sprinting: bool,
    door_pulse_toggle: bool,
    stuck: BotStuckDetector,
    /// Replanning or shuffling sideways at the same obstacle must not rearm a recovery hop.
    recovery_jump_origin: Option<Vec2>,
    traversal: BotTraversalState,
    /// Level time (ms) of the last partial-path continuation request (rate limit).
    last_partial_continue_ms: Option<i32>,
}

impl Default for BotLocomotionState {
    fn default() -> Self {
        Self::new()
    }
}

impl BotLocomotionState {
    /// Create an idle locomotion controller with no active path.
    #[must_use]
    pub fn new() -> Self {
        Self {
            path: None,
            waypoint_index: 0,
            smoothed_angles: Vec3::ZERO,
            angles_initialized: false,
            sprinting: false,
            door_pulse_toggle: false,
            stuck: BotStuckDetector::new(),
            recovery_jump_origin: None,
            traversal: BotTraversalState::new(),
            last_partial_continue_ms: None,
        }
    }

    /// Read-only access to the bot's Classic traversal & world-interaction controllers.
    #[inline]
    #[must_use]
    pub const fn traversal(&self) -> &BotTraversalState {
        &self.traversal
    }

    /// Mutable access to the bot's Classic traversal & world-interaction controllers.
    #[inline]
    #[must_use]
    pub fn traversal_mut(&mut self) -> &mut BotTraversalState {
        &mut self.traversal
    }

    /// Pause stuck-recovery escalation for the upcoming [`Self::step`] tick (e.g. while waiting
    /// for a lift/tram, flipping a `func_button`, or waiting for a manual door to slide open).
    #[inline]
    pub fn set_interaction_pause_stuck(&mut self, paused: bool) {
        self.traversal.interaction_pause_stuck = paused;
    }

    /// Assign a newly planned [`NavPath`] and reset waypoint index & stuck anchor.
    pub fn set_path(&mut self, path: NavPath) {
        self.waypoint_index = if path.waypoints.len() > 1 { 1 } else { 0 };
        self.path = Some(path);
        self.stuck.reset();
        self.traversal.offmesh.reset();
        self.traversal.breakable.reset();
    }

    /// Assign a replanned [`NavPath`] without clearing accumulated stuck timers, so a bot whose
    /// repaths keep running into the same obstacle still escalates to Tier-3 recovery.
    pub fn set_path_keeping_stuck(&mut self, path: NavPath) {
        self.waypoint_index = if path.waypoints.len() > 1 { 1 } else { 0 };
        self.path = Some(path);
        self.traversal.offmesh.reset();
    }

    /// `true` once the bot has stalled past the Tier-1 stuck threshold.
    #[inline]
    #[must_use]
    pub const fn is_stalled(&self) -> bool {
        self.stuck.stalled_ms() >= STUCK_TIER1_MS
    }

    /// Clear the active path and reset stuck/traversal state (e.g. on death, limbo, or map
    /// change).
    pub fn clear_path(&mut self) {
        self.path = None;
        self.waypoint_index = 0;
        self.sprinting = false;
        self.stuck.reset();
        self.recovery_jump_origin = None;
        self.traversal.reset();
    }

    /// Currently assigned path, if any.
    #[inline]
    #[must_use]
    pub fn path(&self) -> Option<&NavPath> {
        self.path.as_ref()
    }

    /// `true` once the bot is on the last leg of a partial path (A* hit its expansion cap or the
    /// goal was unreachable): the rest of the route must be planned from here, or the bot walks to
    /// the partial end and stands there with nothing left to follow.
    #[must_use]
    pub fn partial_path_nearly_consumed(&self) -> bool {
        self.path
            .as_ref()
            .is_some_and(|p| p.partial && self.waypoint_index + 2 >= p.waypoints.len())
    }

    /// Returns `true` (at most once per [`PARTIAL_CONTINUE_INTERVAL_MS`]) when the caller should
    /// queue a continuation path query because [`Self::partial_path_nearly_consumed`]. The rate
    /// limit keeps a bot at a genuine dead end from re-running a capped A* every server frame.
    pub fn take_partial_continuation(&mut self, now_ms: i32) -> bool {
        if !self.partial_path_nearly_consumed() {
            return false;
        }
        if self
            .last_partial_continue_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < PARTIAL_CONTINUE_INTERVAL_MS)
        {
            return false;
        }
        self.last_partial_continue_ms = Some(now_ms);
        true
    }

    /// Active target waypoint along [`Self::path`], if any.
    #[inline]
    #[must_use]
    pub fn current_waypoint(&self) -> Option<NavWaypoint> {
        let path = self.path.as_ref()?;
        path.waypoints.get(self.waypoint_index).copied()
    }

    /// Lookahead waypoint immediately following [`Self::current_waypoint`], if any.
    #[inline]
    #[must_use]
    pub fn next_waypoint(&self) -> Option<NavWaypoint> {
        let path = self.path.as_ref()?;
        path.waypoints.get(self.waypoint_index + 1).copied()
    }

    /// Previous waypoint immediately preceding [`Self::current_waypoint`], if any.
    #[inline]
    #[must_use]
    fn previous_waypoint(&self) -> Option<NavWaypoint> {
        let path = self.path.as_ref()?;
        self.waypoint_index
            .checked_sub(1)
            .and_then(|idx| path.waypoints.get(idx).copied())
    }

    /// Advance past upcoming waypoints matching `blocked` (never the final waypoint or an
    /// off-mesh transition), e.g. path corners that fall under a parked vehicle hull the static
    /// navmesh knows nothing about.
    pub fn skip_waypoints_while(&mut self, mut blocked: impl FnMut(&NavWaypoint) -> bool) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        while self.waypoint_index + 1 < path.waypoints.len()
            && path
                .waypoints
                .get(self.waypoint_index)
                .is_some_and(|wp| wp.offmesh_link.is_none() && !wp.is_offmesh_exit && blocked(wp))
        {
            self.waypoint_index += 1;
        }
    }

    /// Splice `points` into the active path ahead of the current waypoint (e.g. a local detour
    /// around a wall the navmesh path runs through) and restart stuck detection.
    pub fn insert_detour(&mut self, points: &[Vec3]) {
        let Some(path) = self.path.as_mut() else {
            return;
        };
        let idx = self.waypoint_index.min(path.waypoints.len());
        let template = path
            .waypoints
            .get(idx)
            .copied()
            .or_else(|| path.waypoints.last().copied());
        let Some(template) = template else {
            return;
        };
        let inserted = points.iter().map(|&pos| NavWaypoint {
            pos,
            area_flags: NAV_AREA_WALKABLE,
            poly: template.poly,
            offmesh_link: None,
            is_offmesh_exit: false,
        });
        path.waypoints.splice(idx..idx, inserted);
        self.waypoint_index = idx;
        if self.stuck.stalled_ms() < STUCK_TIER2_MS {
            self.stuck.reset();
        }
    }

    /// Advance the active path past every waypoint within `reach_radius` (horizontal) of a
    /// driven vehicle at `origin`, or intermediate waypoints the hull has already driven past along
    /// the outgoing segment. Returns `true` once the final waypoint is reached.
    ///
    /// Seated drivers never run [`Self::step`], so without this the vehicle kept steering at the
    /// path's first waypoint (and the driver's 16u arrival test is far tighter than a hull).
    pub fn advance_vehicle_waypoints(&mut self, origin: Vec3, reach_radius: f32) -> bool {
        let Some(path) = self.path.as_ref() else {
            return false;
        };
        let reach_sq = reach_radius * reach_radius;
        let pass_lat_max = reach_radius * 2.0;
        while let Some(wp) = path.waypoints.get(self.waypoint_index) {
            let dx = wp.pos.x - origin.x;
            let dy = wp.pos.y - origin.y;
            let horiz_sq = dx * dx + dy * dy;
            if horiz_sq <= reach_sq {
                if self.waypoint_index + 1 >= path.waypoints.len() {
                    return true;
                }
                self.waypoint_index += 1;
                continue;
            }
            // If an intermediate non-offmesh corner was clipped slightly wide and the hull is now
            // beside the outgoing leg, advance rather than looping back to touch the vertex.
            if wp.offmesh_link.is_none()
                && !wp.is_offmesh_exit
                && let Some(next_wp) = path.waypoints.get(self.waypoint_index + 1)
            {
                let seg = Vec2::new(next_wp.pos.x - wp.pos.x, next_wp.pos.y - wp.pos.y);
                let seg_len = seg.length();
                if seg_len > 16.0 {
                    let seg_dir = seg / seg_len;
                    let rel = Vec2::new(origin.x - wp.pos.x, origin.y - wp.pos.y);
                    let along = rel.dot(seg_dir);
                    let lateral = seg_dir.perp_dot(rel).abs();
                    if along > 0.0 && along < seg_len && lateral <= pass_lat_max {
                        self.waypoint_index += 1;
                        continue;
                    }
                }
            }
            return false;
        }
        false
    }

    /// Computes a Pure Pursuit lookahead target along the remaining vehicle polyline at horizontal
    /// arc-length `lookahead_dist` ahead of `origin`, plus the most constraining upcoming corner
    /// `(distance_along_path, turn_angle_deg)` within `preview_dist` for anticipatory braking.
    ///
    /// Never pulls the lookahead point past a sharp corner (`> 35°`) or off-mesh transition so wide
    /// hulls don't cut across building corners.
    #[must_use]
    pub fn vehicle_lookahead_and_corner(
        &self,
        origin: Vec3,
        lookahead_dist: f32,
        preview_dist: f32,
    ) -> Option<(Vec3, Option<(f32, f32)>)> {
        let path = self.path.as_ref()?;
        let first_wp = path.waypoints.get(self.waypoint_index)?;
        let lookahead = lookahead_dist.max(16.0);
        let preview = preview_dist.max(lookahead);

        let mut lookahead_pt: Option<Vec3> = None;
        let mut best_corner: Option<(f32, f32, f32)> = None; // (severity, dist, angle_deg)
        let mut accum = 0.0_f32;
        let mut prev = origin;

        for idx in self.waypoint_index..path.waypoints.len() {
            let wp = path.waypoints[idx];
            let seg_xy = Vec2::new(wp.pos.x - prev.x, wp.pos.y - prev.y);
            let seg_len = seg_xy.length();

            if lookahead_pt.is_none() && seg_len > 1e-3 && accum + seg_len >= lookahead {
                let t = ((lookahead - accum) / seg_len).clamp(0.0, 1.0);
                lookahead_pt = Some(prev.lerp(wp.pos, t));
            }

            let dist_to_wp = accum + seg_len;
            if let Some(next_wp) = path.waypoints.get(idx + 1) {
                let next_xy = Vec2::new(next_wp.pos.x - wp.pos.x, next_wp.pos.y - wp.pos.y);
                let next_len = next_xy.length();
                if seg_len > 1e-3 && next_len > 1e-3 {
                    let dot = (seg_xy / seg_len).dot(next_xy / next_len).clamp(-1.0, 1.0);
                    let turn_deg = dot.acos().to_degrees();
                    if dist_to_wp <= preview && turn_deg > 18.0 {
                        let severity = (turn_deg - 15.0) / (dist_to_wp + 150.0);
                        if best_corner.is_none_or(|(best_s, _, _)| severity > best_s) {
                            best_corner = Some((severity, dist_to_wp, turn_deg));
                        }
                    }
                    // Anchor lookahead at sharp corners or off-mesh transitions so hulls round the
                    // vertex rather than cutting diagonally into inner walls.
                    if lookahead_pt.is_none()
                        && (turn_deg > 35.0 || wp.offmesh_link.is_some() || wp.is_offmesh_exit)
                    {
                        lookahead_pt = Some(wp.pos);
                    }
                }
            }

            accum = dist_to_wp;
            prev = wp.pos;
            if lookahead_pt.is_some() && accum >= preview {
                break;
            }
        }

        let target = lookahead_pt
            .unwrap_or_else(|| path.waypoints.last().map_or(first_wp.pos, |last| last.pos));
        let corner = best_corner.map(|(_, d, ang)| (d, ang));
        Some((target, corner))
    }

    /// Synthesize one physics-true [`UserCmd`] steering the bot along its active [`NavPath`],
    /// handling crouch/prone/ladder/water/door traversal, local obstacle avoidance, stamina
    /// conservation, and tiered stuck recovery.
    pub fn step(
        &mut self,
        obs: &BotLocomotionObservation,
        difficulty: BotDifficulty,
        obstacles: &[LocalObstacle],
        allow_kill_fallback: bool,
    ) -> LocomotionStepResult {
        if !self.angles_initialized {
            self.smoothed_angles = if obs.view_angles.is_finite() {
                obs.view_angles
            } else {
                Vec3::ZERO
            };
            self.angles_initialized = true;
        }

        let is_water_portal = |wp: NavWaypoint| {
            wp.area_flags & NAV_AREA_WATER != 0
                && wp.area_flags & NAV_AREA_LADDER == 0
                && wp.offmesh_link.is_none()
                && !wp.is_offmesh_exit
        };
        // Advance past waypoints already reached.
        let mut reached_goal = false;
        while let Some(wp) = self.current_waypoint() {
            let delta = wp.pos - obs.origin;
            // Water portals are sampled on the riverbed. A surface swimmer need only
            // pass the crossing in XY. Keep 3D precision for explicit dives and links.
            let crossing = is_water_portal(wp) && self.next_waypoint().is_some();
            let reached = if crossing {
                delta.truncate().length_squared() <= WAYPOINT_REACH_RADIUS * WAYPOINT_REACH_RADIUS
            } else if wp.area_flags & NAV_AREA_LADDER != 0 && delta.z > 14.0 {
                // Stay on the ladder through the top lip. Switching to a flat
                // approach one hull height early can drop the bot back down.
                false
            } else if wp.offmesh_link.is_some()
                || (wp.area_flags & (NAV_AREA_LADDER | NAV_AREA_WATER)) != 0
            {
                delta.length_squared() <= OFFMESH_REACH_RADIUS * OFFMESH_REACH_RADIUS
            } else {
                let horiz_sq = delta.x * delta.x + delta.y * delta.y;
                horiz_sq <= WAYPOINT_REACH_RADIUS * WAYPOINT_REACH_RADIUS && delta.z.abs() <= 72.0
            };
            if !reached {
                break;
            }
            if let Some(path) = &self.path {
                if self.waypoint_index + 1 < path.waypoints.len() {
                    self.waypoint_index += 1;
                } else {
                    reached_goal = true;
                    break;
                }
            }
        }

        let target_wp = if reached_goal {
            None
        } else {
            self.current_waypoint()
        };
        let next_wp = if reached_goal {
            None
        } else {
            self.next_waypoint()
        };
        let prev_wp = self.previous_waypoint();

        let mut cmd = UserCmd {
            server_time: obs.server_time_ms,
            weapon: obs.weapon,
            ..UserCmd::default()
        };

        // Determine local obstacle responses ahead of the bot before updating stuck detection so
        // actively clearing a blocking breakable (`func_explosive` glass/wood/grate) pauses stuck
        // recovery instead of triggering jump-strafe / repath / `/kill` loops.
        let mut jump_over_prone = false;
        let mut sidestep_sign: f32 = 0.0;
        let mut breakable_aim: Option<Vec3> = None;
        let mut breakable_id: Option<i32> = None;
        let mut near_closed_door = false;

        let travel_dir_xy = target_wp
            .map(|wp| Vec2::new(wp.pos.x - obs.origin.x, wp.pos.y - obs.origin.y))
            .filter(|v| v.length_squared() > 1e-4)
            .map(Vec2::normalize);

        for &obstacle in obstacles {
            match obstacle {
                LocalObstacle::PronePlayer { pos, radius } => {
                    let rel = pos - obs.origin;
                    let horiz_d = Vec2::new(rel.x, rel.y).length();
                    let threshold = radius.max(24.0) + 42.0;
                    if horiz_d <= threshold
                        && rel.z.abs() <= 40.0
                        && travel_dir_xy.is_none_or(|dir| {
                            Vec2::new(rel.x, rel.y).normalize_or_zero().dot(dir) > 0.35
                        })
                    {
                        jump_over_prone = true;
                    }
                }
                LocalObstacle::BlockingTeammate { pos, radius } => {
                    let rel = pos - obs.origin;
                    let rel_xy = Vec2::new(rel.x, rel.y);
                    let horiz_d = rel_xy.length();
                    let threshold = radius.max(18.0) + 36.0;
                    if horiz_d > 1e-3 && horiz_d <= threshold && rel.z.abs() <= 64.0 {
                        if let Some(dir) = travel_dir_xy {
                            let fwd_dot = (rel_xy / horiz_d).dot(dir);
                            if fwd_dot > 0.4 {
                                // Positive cross product: teammate on left -> strafe right (+1).
                                let cross = dir.x * rel_xy.y - dir.y * rel_xy.x;
                                sidestep_sign = if cross >= 0.0 { 1.0 } else { -1.0 };
                            }
                        } else {
                            sidestep_sign = 1.0;
                        }
                    }
                }
                LocalObstacle::BreakableBarrier { pos, aim_point } => {
                    if pos.distance_squared(obs.origin) <= 220.0 * 220.0 {
                        breakable_aim = Some(aim_point);
                        // Quantize position into a deterministic obstacle ID when caller didn't
                        // supply an explicit brush model ID.
                        let qx = (pos.x * 0.125).round() as i32;
                        let qy = (pos.y * 0.125).round() as i32;
                        let qz = (pos.z * 0.125).round() as i32;
                        breakable_id = Some(
                            qx.wrapping_mul(73_856_093)
                                ^ qy.wrapping_mul(19_349_663)
                                ^ qz.wrapping_mul(83_492_791),
                        );
                    }
                }
                LocalObstacle::ClosedDoor { pos } => {
                    let door_r2 = DOOR_ACTIVATE_RADIUS * DOOR_ACTIVATE_RADIUS;
                    if pos.distance_squared(obs.origin) <= door_r2 {
                        near_closed_door = true;
                    }
                }
            }
        }

        let clearing_breakable = self.traversal.breakable.update(breakable_id, obs.dt_ms);

        // Evaluate medium & off-mesh traversal controllers.
        let wp_area_flags = target_wp.map_or(0, |wp| wp.area_flags);
        let target_is_ladder = (wp_area_flags & NAV_AREA_LADDER) != 0;
        let target_is_water = (wp_area_flags & NAV_AREA_WATER) != 0;

        let ladder_out = if let Some(wp) = target_wp {
            self.traversal.ladder.step(&LadderStepInput {
                dt_ms: obs.dt_ms,
                origin: obs.origin,
                velocity: obs.velocity,
                on_ladder: obs.on_ladder,
                target_pos: wp.pos,
                next_walkable_pos: next_wp.map(|n| n.pos),
                ladder_normal: None,
                waypoint_is_ladder: target_is_ladder,
            })
        } else {
            self.traversal.ladder.reset();
            LadderStepOutput {
                phase: LadderPhase::Inactive,
                active: false,
                desired_pitch: 0.0,
                desired_yaw: self.smoothed_angles.y,
                forward_move: 0,
                right_move: 0,
                up_move: 0,
                dismount_complete: false,
            }
        };
        if ladder_out.dismount_complete
            && let Some(path) = &self.path
            && self.waypoint_index + 1 < path.waypoints.len()
        {
            self.waypoint_index += 1;
        }

        // Keep intermediate river crossings at the surface, even if the next portal
        // is far below us. The final underwater destination can still require a dive.
        let water_target = target_wp.map(|wp| {
            let mut pos = wp.pos;
            if is_water_portal(wp) && next_wp.is_some() {
                pos.z = obs.origin.z + if obs.water_level >= 3 { 32.0 } else { 0.0 };
            }
            pos
        });
        let water_out = self.traversal.water.step(&WaterStepInput {
            origin: obs.origin,
            water_level: obs.water_level,
            air_left_ms: obs.air_left_ms,
            weapon: obs.weapon,
            target_pos: water_target,
            target_is_water,
            target_is_ladder,
        });

        let is_offmesh_special = target_wp.is_some_and(|wp| {
            !target_is_ladder
                && (wp.offmesh_link.is_some()
                    || (wp.area_flags
                        & (NAV_AREA_DROP | NAV_AREA_PRONE | NAV_AREA_JUMP_PAD | NAV_AREA_TELEPORT))
                        != 0)
        });
        let offmesh_out = if is_offmesh_special && let Some(wp) = target_wp {
            let (om_start, om_end) = if !wp.is_offmesh_exit
                && let Some(nwp) = next_wp
                && nwp.is_offmesh_exit
            {
                (wp.pos, nwp.pos)
            } else {
                (prev_wp.map_or(obs.origin, |p| p.pos), wp.pos)
            };
            let link_id = wp.offmesh_link.unwrap_or(self.waypoint_index);
            let out = self.traversal.offmesh.step(&OffMeshStepInput {
                dt_ms: obs.dt_ms,
                origin: obs.origin,
                velocity: obs.velocity,
                is_prone: obs.is_prone,
                sprint_time_ms: obs.sprint_time_ms,
                link_id,
                start: om_start,
                end: om_end,
                area_flags: wp.area_flags,
                current_yaw: self.smoothed_angles.y,
            });
            if out.teleport_completed
                && let Some(path) = &self.path
                && self.waypoint_index + 1 < path.waypoints.len()
            {
                self.waypoint_index += 1;
            }
            Some(out)
        } else {
            self.traversal.offmesh.tick_cooldowns(obs.dt_ms);
            None
        };

        let wants_to_move = target_wp.is_some();
        let interaction_paused = self.traversal.interaction_pause_stuck;
        self.traversal.interaction_pause_stuck = false;
        let stuck_paused = !obs.match_active
            || obs.post_revive_grace_ms > 0
            || clearing_breakable
            || interaction_paused
            || offmesh_out.is_some_and(|o| o.pause_stuck);
        // Combat can deliberately strafe or retreat. Keep displacement-based recovery
        // for that and for traversal controllers that steer independently of the path.
        let vertical_progress = obs.on_ladder || ladder_out.active || obs.water_level >= 2;
        let ground_target = target_wp
            .filter(|_| !vertical_progress && !obs.in_combat && offmesh_out.is_none())
            .map(|wp| wp.pos.truncate());
        let stuck_action = self.stuck.track(
            obs.origin,
            obs.dt_ms,
            wants_to_move && !stuck_paused,
            allow_kill_fallback,
            vertical_progress,
            ground_target,
        );
        let repath_requested = matches!(stuck_action, StuckRecoveryAction::Repath);

        // Compute desired look angles (pitch, yaw) in id Tech 3 Z-up space.
        let mut desired_pitch = 0.0_f32;
        let mut desired_yaw = self.smoothed_angles.y;

        let on_ladder_mode = ladder_out.active;
        let in_water_mode = water_out.active;
        let needs_surface = water_out.mode == WaterNavMode::Surfacing;
        let duct_posture = duct_posture_for_area_flags(wp_area_flags);
        let crouch_area = duct_posture == DuctPosture::Crouched;
        let prone_area = duct_posture == DuctPosture::Prone;
        let door_r2 = DOOR_ACTIVATE_RADIUS * DOOR_ACTIVATE_RADIUS;
        let doorway_area = target_wp.is_some_and(|wp| {
            (wp.area_flags & NAV_AREA_DOORWAY) != 0
                && wp.pos.distance_squared(obs.origin) <= door_r2
        });

        if let Some(aim_pt) = breakable_aim {
            let (p, y) = look_angles_to(obs.origin, aim_pt);
            desired_pitch = p;
            desired_yaw = y;
        } else if on_ladder_mode {
            desired_pitch = ladder_out.desired_pitch;
            desired_yaw = ladder_out.desired_yaw;
        } else if let Some(wp) = target_wp {
            let (p, y) = look_angles_to(obs.origin, wp.pos);
            desired_yaw = y;
            if in_water_mode {
                desired_pitch = water_out.desired_pitch;
            } else {
                desired_pitch = p.clamp(-25.0, 25.0);
            }
        } else if needs_surface {
            desired_pitch = water_out.desired_pitch;
        }

        // Smoothly slew view angles according to difficulty turn rate.
        let dt_sec = (obs.dt_ms as f32) * 0.001;
        let max_step = (difficulty.max_turn_deg_per_sec() * dt_sec).max(0.0);
        let next_pitch = approach_angle_clamped(self.smoothed_angles.x, desired_pitch, max_step);
        self.smoothed_angles.x = next_pitch.clamp(-89.0, 89.0);
        self.smoothed_angles.y =
            approach_angle_wrapped(self.smoothed_angles.y, desired_yaw, max_step);
        self.smoothed_angles.z = 0.0;

        // Quantize `(desired_view_angles - delta_angles)` into Protocol 84 `UserCmd::angles`.
        cmd.set_view_angles(
            self.smoothed_angles.x - obs.delta_angles.x,
            self.smoothed_angles.y - obs.delta_angles.y,
            -obs.delta_angles.z,
        );

        // Synthesize movement axes (`forward_move`, `right_move`, `up_move`).
        if let Some(wp) = target_wp {
            let to_wp = wp.pos - obs.origin;
            let horiz = Vec2::new(to_wp.x, to_wp.y);
            let horiz_len = horiz.length();

            if on_ladder_mode {
                cmd.forward_move = ladder_out.forward_move;
                cmd.right_move = ladder_out.right_move;
                cmd.up_move = ladder_out.up_move;
            } else if horiz_len > 1e-3 {
                let wish_xy = horiz / horiz_len;
                let yaw_rad = self.smoothed_angles.y.to_radians();
                let fwd = Vec2::new(yaw_rad.cos(), yaw_rad.sin());
                // Right-handed Z-up: `right = forward × +Z = (sin(yaw), -cos(yaw))`.
                let right = Vec2::new(yaw_rad.sin(), -yaw_rad.cos());

                let mut f_val = wish_xy.dot(fwd);
                let mut r_val = wish_xy.dot(right);
                if sidestep_sign != 0.0 {
                    r_val = (r_val + sidestep_sign * 0.95).clamp(-1.0, 1.0);
                }
                if breakable_aim.is_some() && horiz_len < 64.0 {
                    f_val *= 0.25;
                }
                cmd.forward_move = (f_val * 127.0).round().clamp(-127.0, 127.0) as i8;
                cmd.right_move = (r_val * 127.0).round().clamp(-127.0, 127.0) as i8;
            }

            // Posture, medium vertical control, and off-mesh maneuver execution (`up_move`).
            if prone_area && !in_water_mode && !on_ladder_mode {
                let om_toggled = offmesh_out.is_some_and(|om| om.toggle_prone);
                if om_toggled || (!obs.is_prone && self.traversal.offmesh.request_prone_toggle()) {
                    cmd.wbuttons |= buttons::WBUTTON_PRONE;
                }
            } else if crouch_area && !in_water_mode && !on_ladder_mode {
                cmd.up_move = -127;
                // Stand up from prone if needed before crouch-walking.
                if obs.is_prone && self.traversal.offmesh.request_prone_toggle() {
                    cmd.wbuttons |= buttons::WBUTTON_PRONE;
                }
            } else if in_water_mode && !on_ladder_mode {
                cmd.up_move = water_out.up_move;
                if water_out.water_jump_exit {
                    cmd.forward_move = 127;
                }
            } else if let Some(om) = offmesh_out {
                if om.up_move != 0 {
                    cmd.up_move = om.up_move;
                }
                if om.toggle_prone {
                    cmd.wbuttons |= buttons::WBUTTON_PRONE;
                }
            } else if jump_over_prone && !on_ladder_mode {
                cmd.up_move = 127;
            }

            // Stand up from prone on normal ground before running (rate-limited rising edge).
            if obs.is_prone
                && !crouch_area
                && !prone_area
                && self.traversal.offmesh.request_prone_toggle()
            {
                cmd.wbuttons |= buttons::WBUTTON_PRONE;
            }

            // Sprint / stamina management with hysteresis.
            let remaining_dist = self.remaining_path_distance(obs.origin);
            let offmesh_sprint = offmesh_out.is_some_and(|o| o.sprint);
            let sprint_allowed = !crouch_area
                && !prone_area
                && !on_ladder_mode
                && obs.water_level < 2
                && !obs.is_prone
                && cmd.forward_move > 64
                && (obs.urgent
                    || offmesh_sprint
                    || (!obs.in_combat && remaining_dist >= difficulty.sprint_min_distance()));

            if sprint_allowed {
                if (obs.urgent || offmesh_sprint) && obs.sprint_time_ms > 500 {
                    self.sprinting = true;
                } else if self.sprinting {
                    if obs.sprint_time_ms <= SPRINT_STOP_STAMINA_MS {
                        self.sprinting = false;
                    }
                } else if obs.sprint_time_ms >= SPRINT_RESUME_STAMINA_MS {
                    self.sprinting = true;
                }
            } else {
                self.sprinting = false;
            }

            if self.sprinting {
                cmd.buttons |= buttons::BUTTON_SPRINT;
            }
        } else if needs_surface {
            // Even without a waypoint, never drown while submerged.
            cmd.up_move = 127;
        }

        // Door activation (`+activate` pulsed every other tick so edge-triggered doors respond).
        if near_closed_door || doorway_area {
            self.door_pulse_toggle = !self.door_pulse_toggle;
            if self.door_pulse_toggle {
                cmd.buttons |= buttons::BUTTON_ACTIVATE;
            }
        } else {
            self.door_pulse_toggle = false;
        }

        // Shoot blocking breakables (`func_explosive`), strictly suppressing non-waterproof fire
        // while fully submerged (`water_level == 3`).
        if breakable_aim.is_some() && !water_out.suppress_non_waterproof_fire {
            cmd.buttons |= buttons::BUTTON_ATTACK;
        } else if obs.ammo_in_clip <= 0 && obs.ammo_reserve > 0 && !obs.in_combat {
            cmd.wbuttons |= buttons::WBUTTON_RELOAD;
        }

        // The repath tick releases jump, so holding it on every other recovery tick
        // would trigger another hop on the same spot. Keep strafing and probing for
        // detours, but wait until we have left the obstacle before jumping again.
        let xy = obs.origin.truncate();
        if self.recovery_jump_origin.is_some_and(|start| {
            start.distance_squared(xy) >= (2.0 * WAYPOINT_REACH_RADIUS).powi(2)
        }) {
            self.recovery_jump_origin = None;
        }
        if let StuckRecoveryAction::JumpAndStrafe { strafe_sign } = stuck_action {
            cmd.right_move = strafe_sign.saturating_mul(127);
            if !crouch_area
                && !prone_area
                && !on_ladder_mode
                && !in_water_mode
                && self.recovery_jump_origin.is_none()
            {
                cmd.up_move = 127;
                self.recovery_jump_origin = Some(xy);
            }
            cmd.buttons &= !buttons::BUTTON_SPRINT;
        }

        // Final underwater waterproof safety guard.
        if water_out.suppress_non_waterproof_fire {
            cmd.buttons &= !buttons::BUTTON_ATTACK;
        }

        LocomotionStepResult {
            cmd,
            stuck_action,
            repath_requested,
            reached_goal,
        }
    }

    fn remaining_path_distance(&self, origin: Vec3) -> f32 {
        let Some(path) = &self.path else {
            return 0.0;
        };
        let Some(first) = path.waypoints.get(self.waypoint_index) else {
            return 0.0;
        };
        let mut total = origin.distance(first.pos);
        for win in path.waypoints[self.waypoint_index..].windows(2) {
            total += win[0].pos.distance(win[1].pos);
        }
        total
    }
}

/// Computes id Tech 3 Z-up `(pitch_deg, yaw_deg)` looking from `from` toward `to`.
///
/// In id Tech 3, negative pitch looks upward (`+Z`) and positive pitch looks downward (`-Z`).
#[inline]
#[must_use]
pub fn look_angles_to(from: Vec3, to: Vec3) -> (f32, f32) {
    let d = to - from;
    let horiz = (d.x * d.x + d.y * d.y).sqrt();
    let yaw = if horiz > 1e-4 {
        d.y.atan2(d.x).to_degrees()
    } else {
        0.0
    };
    let pitch = if horiz > 1e-4 || d.z.abs() > 1e-4 {
        (-d.z.atan2(horiz).to_degrees()).clamp(-89.0, 89.0)
    } else {
        0.0
    };
    (pitch, yaw)
}

#[inline]
fn approach_angle_wrapped(current: f32, target: f32, max_step: f32) -> f32 {
    let delta = shortest_deg_delta(current, target);
    if delta.abs() <= max_step {
        target
    } else {
        current + delta.signum() * max_step
    }
}

#[inline]
fn approach_angle_clamped(current: f32, target: f32, max_step: f32) -> f32 {
    let delta = target - current;
    if delta.abs() <= max_step {
        target
    } else {
        current + delta.signum() * max_step
    }
}

#[cfg(test)]
mod difficulty_and_moveskill_tests {
    use super::*;

    #[test]
    fn difficulty_0_to_6_tiers_scale_monotonically_and_preserve_omnibot_ids() {
        assert_eq!(BotDifficulty::ALL.len(), 7);
        for (idx, &tier) in BotDifficulty::ALL.iter().enumerate() {
            assert_eq!(tier.as_i32(), idx as i32);
            assert_eq!(BotDifficulty::from_i32(idx as i32), tier);
        }
        assert_eq!(BotDifficulty::from_i32(-5), BotDifficulty::Novice);
        assert_eq!(BotDifficulty::from_i32(99), BotDifficulty::Insane);
        assert_eq!(BotDifficulty::default(), BotDifficulty::Hard);

        for pair in BotDifficulty::ALL.windows(2) {
            assert!(pair[1].max_turn_deg_per_sec() > pair[0].max_turn_deg_per_sec());
            assert!(pair[1].sprint_min_distance() < pair[0].sprint_min_distance());
        }
    }

    #[test]
    fn difficulty_mode_handles_negative_one_random_and_profile_bounds() {
        assert_eq!(
            BotDifficultyMode::from_i32(-1),
            BotDifficultyMode::PerBotRandom
        );
        assert_eq!(BotDifficultyMode::PerBotRandom.as_i32(), -1);
        assert_eq!(
            BotDifficultyMode::from_i32(4),
            BotDifficultyMode::Fixed(BotDifficulty::Expert)
        );
        assert_eq!(
            BotDifficultyMode::Fixed(BotDifficulty::Normal)
                .resolve_for_bot(42, Some((BotDifficulty::Expert, BotDifficulty::Insane)),),
            BotDifficulty::Normal
        );

        let mut seen_distinct = std::collections::HashSet::new();
        for seed in 0..32u64 {
            let resolved = BotDifficultyMode::PerBotRandom
                .resolve_for_bot(seed, Some((BotDifficulty::Normal, BotDifficulty::Expert)));
            assert!((BotDifficulty::Normal..=BotDifficulty::Expert).contains(&resolved));
            seen_distinct.insert(resolved);
        }
        assert!(
            seen_distinct.len() >= 2,
            "per-bot random mode must vary across seeds"
        );
    }

    #[test]
    fn moveskill_0_to_4_scales_strafing_crouch_sprint_jump_and_evasion() {
        assert_eq!(BotMoveSkill::ALL.len(), 5);
        for (idx, &skill) in BotMoveSkill::ALL.iter().enumerate() {
            assert_eq!(skill.as_i32(), idx as i32);
            assert_eq!(BotMoveSkill::from_i32(idx as i32), skill);
        }

        let p0 = BotMoveSkill::None.profile();
        let p1 = BotMoveSkill::Basic.profile();
        let p2 = BotMoveSkill::Tactical.profile();
        let p3 = BotMoveSkill::Agile.profile();
        let p4 = BotMoveSkill::Evasive.profile();

        assert!(!p0.strafe_enabled && !p0.crouch_dodge_enabled && !p0.sprint_jump_enabled);
        assert!(p1.strafe_enabled && !p1.crouch_dodge_enabled && !p1.sprint_jump_enabled);
        assert!(p2.strafe_enabled && p2.crouch_dodge_enabled && !p2.sprint_strafe_enabled);
        assert!(p3.strafe_enabled && p3.crouch_dodge_enabled && p3.sprint_jump_enabled);
        assert!(p4.strafe_period_ms < p3.strafe_period_ms);
        assert!(p4.sprint_jump_period_ms < p3.sprint_jump_period_ms);
        assert!(p4.evasion_reaction_scale > p3.evasion_reaction_scale);
        assert!(p3.evasion_reaction_scale > p2.evasion_reaction_scale);
        assert!(p2.evasion_reaction_scale > p1.evasion_reaction_scale);
        assert!(p1.evasion_reaction_scale > p0.evasion_reaction_scale);
    }
}
