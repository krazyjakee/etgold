//! Difficulty-scaled aiming, full W:ET / ET:Legacy weapon discipline (overheat feathering,
//! ballistic lead, self-splash/FF/waterproof safety, scoped `SnipeDelay`, Engineer charge
//! conservation), and tactical combat movement.
//!
//! Pure Rust (Bevy-free) in native id Tech 3 right-handed Z-up Quake units (`glam::Vec3`).

mod aim;
mod movement;
mod weapon_select;

#[cfg(test)]
mod tests;

pub use aim::{
    ADJUST_AIM_MAX_OFFSET, AdjustAimState, AimStepOutput, BotAimController,
    DifficultyCombatProfile, compute_ballistic_aim_point, friendly_in_line_of_fire,
};
pub use movement::{
    CombatMovementOutput, CombatMovementSuppress, compute_combat_movement,
    compute_combat_movement_with_skill,
};
pub use weapon_select::{
    OwnedWeaponAmmo, WeaponCategory, WeaponCombatSpec, WeaponSelectContext, select_best_weapon,
    weapon_combat_spec,
};

/// Default W:ET explosive splash safety radius (Quake units; prevents self-damage on close-range
/// rockets, rifle grenades, and hand grenades).
pub const DEFAULT_SPLASH_SAFETY_RADIUS: f32 = 256.0;

/// Standard W:ET world gravity (Quake units/sec^2) used for ballistic arc compensation.
pub const ET_GRAVITY: f32 = 800.0;

/// Normalized weapon heat threshold at which overheating weapons feather (release trigger).
pub const HEAT_FEATHER_HIGH: f32 = 0.80;

/// Normalized weapon heat threshold at which feathered weapons resume firing.
pub const HEAT_FEATHER_LOW: f32 = 0.45;
