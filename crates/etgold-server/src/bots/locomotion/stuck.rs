//! Progress-based stuck detection and tiered unblock recovery.

use glam::{Vec2, Vec3};

/// Displacement (Quake units) considered meaningful forward progress by stuck detection
/// (horizontal only unless climbing a ladder or swimming).
const STUCK_PROGRESS_EPS: f32 = 12.0;

/// Elapsed stalled time (ms) before entering Tier-1 jump/strafe unblock recovery.
pub const STUCK_TIER1_MS: u32 = 700;

/// Elapsed stalled time (ms) before entering Tier-2 repath recovery.
pub const STUCK_TIER2_MS: u32 = 1_800;

/// Elapsed stalled time (ms) before entering Tier-3 `/kill` fallback (when enabled).
pub const STUCK_TIER3_KILL_MS: u32 = 6_000;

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

    pub(super) fn track(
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
