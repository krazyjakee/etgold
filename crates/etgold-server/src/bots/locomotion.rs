//! Physics-true [`etgold_net::UserCmd`] synthesis, posture/medium traversal, local obstacle
//! avoidance, and tiered stuck recovery for native `etgold-server` bots.
//!
//! All coordinates are native id Tech 3 **right-handed Z-up** (`glam::Vec3`), and all produced
//! [`etgold_net::UserCmd`] inputs feed directly into standard `etgold_physics::pmove` — never
//! teleporting or bypassing collision.

mod path_follow;
mod skill;
mod stuck;
#[cfg(test)]
mod tests;

use etgold_physics::weapon::ATTRIBUT_FIRE_UNDERWATER;
use etgold_physics::{HOLDBREATHTIME, MAX_SPRINT_TIME, weapon_entry};
use glam::Vec3;

pub use path_follow::{BotLocomotionState, LocomotionStepResult, look_angles_to};
pub use skill::{
    BotDifficulty, BotDifficultyMode, BotMoveSkill, MAX_BOT_DIFFICULTY_TIER,
    MIN_BOT_DIFFICULTY_TIER, MoveSkillProfile,
};
pub use stuck::{
    BotStuckDetector, STUCK_TIER1_MS, STUCK_TIER2_MS, STUCK_TIER3_KILL_MS, StuckRecoveryAction,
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

/// Minimum interval (ms) between partial-path continuation queries for one bot.
pub const PARTIAL_CONTINUE_INTERVAL_MS: i32 = 1_000;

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
