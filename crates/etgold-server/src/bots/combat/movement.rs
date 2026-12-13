//! Tactical combat strafing, sprint-strafing, crouch-dodging, and cover retreat.

use crate::bots::locomotion::{BotDifficulty, BotMoveSkill, SPRINT_STOP_STAMINA_MS};

/// Conditions that automatically suppress lateral combat strafing (`goal_combatmovement`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CombatMovementSuppress {
    pub reviving: bool,
    pub zoomed: bool,
    pub deployed_heavy: bool,
    pub on_ladder: bool,
    pub swimming: bool,
    pub prone: bool,
}

impl CombatMovementSuppress {
    /// Returns `true` if combat strafing must be suppressed this tick.
    #[inline]
    #[must_use]
    pub const fn any(self) -> bool {
        self.reviving
            || self.zoomed
            || self.deployed_heavy
            || self.on_ladder
            || self.swimming
            || self.prone
    }
}

/// Tactical combat movement output merged into a bot's [`etgold_net::UserCmd`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CombatMovementOutput {
    pub forward_move: i8,
    pub right_move: i8,
    pub up_move: i8,
    pub sprint: bool,
    pub retreat_to_cover: bool,
}

/// Compute distance- and difficulty-scaled combat strafing, ET sprint-strafing, crouching, and
/// wounded/reloading cover retreat (`goal_combatmovement`), deriving `BotMoveSkill` from
/// `difficulty`.
#[must_use]
pub fn compute_combat_movement(
    server_time_ms: i32,
    health: i32,
    reloading: bool,
    sprint_time_ms: i32,
    target_distance: f32,
    difficulty: BotDifficulty,
    suppress: CombatMovementSuppress,
) -> CombatMovementOutput {
    compute_combat_movement_with_skill(
        server_time_ms,
        health,
        reloading,
        sprint_time_ms,
        target_distance,
        BotMoveSkill::default_for_difficulty(difficulty),
        suppress,
    )
}

/// Compute combat movement parameterized by an explicit independent [`BotMoveSkill`] (`0..=4`):
/// strafing, crouch-dodging, sprint-strafing, sprint-jumping, and cover retreat.
#[must_use]
pub fn compute_combat_movement_with_skill(
    server_time_ms: i32,
    health: i32,
    reloading: bool,
    sprint_time_ms: i32,
    target_distance: f32,
    move_skill: BotMoveSkill,
    suppress: CombatMovementSuppress,
) -> CombatMovementOutput {
    if suppress.any() {
        return CombatMovementOutput::default();
    }

    let skill = move_skill.profile();
    let retreat_to_cover = health <= skill.retreat_health_threshold || reloading;

    if !skill.strafe_enabled {
        return CombatMovementOutput {
            forward_move: if retreat_to_cover { -127 } else { 0 },
            right_move: 0,
            up_move: if health > 50 && target_distance > 500.0 {
                -127
            } else {
                0
            },
            sprint: false,
            retreat_to_cover,
        };
    }

    let now_ms = server_time_ms.max(0);
    let period_ms = skill.strafe_period_ms.max(1);
    let phase = (now_ms / period_ms) & 1;
    let strafe_mag = (127.0 * skill.strafe_speed_scale).round().clamp(1.0, 127.0) as i8;
    let strafe_dir: i8 = if phase == 0 { strafe_mag } else { -strafe_mag };

    let forward_move = if retreat_to_cover {
        -127
    } else if target_distance > 1_100.0 {
        96
    } else if target_distance < 180.0 {
        -96
    } else {
        0
    };

    let sprint = skill.sprint_strafe_enabled
        && sprint_time_ms > SPRINT_STOP_STAMINA_MS
        && (retreat_to_cover || target_distance < 900.0);

    // Sprint-jumping (moveskill 3..=4) and crouch-dodging (moveskill 2..=4) on distinct phases.
    let mut up_move: i8 = 0;
    if skill.sprint_jump_enabled
        && sprint
        && target_distance < 700.0
        && skill.sprint_jump_period_ms > 0
        && (now_ms % skill.sprint_jump_period_ms) < 120
    {
        up_move = 127;
    } else if skill.crouch_dodge_enabled
        && !sprint
        && (220.0..=1_400.0).contains(&target_distance)
        && skill.crouch_dodge_period_ms > 0
        && (now_ms % skill.crouch_dodge_period_ms) < 280
    {
        up_move = -127;
    }

    CombatMovementOutput {
        forward_move,
        right_move: strafe_dir,
        up_move,
        sprint,
        retreat_to_cover,
    }
}
