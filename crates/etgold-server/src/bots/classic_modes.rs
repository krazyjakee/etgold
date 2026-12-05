//! Zero-script classic Wolfenstein: Enemy Territory bot AI for Objective, Stopwatch, Campaign,
//! and Last Man Standing gametypes.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`), combining zero-script
//! BSP entity auto-discovery ([`discover_classic_goals`]), optional `.bot.toml` declarative hints
//! ([`ClassicBotHints`]), utility scoring over classic W:ET goals, and [`EmplacementController`]
//! static MG42/AA gunnery.

mod discovery;
mod emplacements;
mod hints;
mod scoring;
mod types;

#[cfg(test)]
mod tests;

pub use discovery::discover_classic_goals;
pub use emplacements::{
    EmplacementArcParams, EmplacementController, EmplacementDismountReason, EmplacementStepInput,
    EmplacementStepOutput,
};
pub use hints::{
    BotHintSpot, ClassicBotHints, DefendingTeamOverride, ObjectiveHintOverride, ObjectiveMapHints,
};
pub use types::{
    ArmedDynamite, BotHintSpotKind, CabinetKind, CarryableState, ClassicActionDecision,
    ClassicActionKind, ClassicBotContext, ClassicGameMode, ClassicGoal, ClassicGoalKind,
    ClassicMapGoals, ClassicSpawnPoint, DEFAULT_MG42_HALF_HARC_DEG, DEFAULT_MG42_VARC_DEG,
    DEFAULT_VEHICLE_ESCORT_RADIUS, EmplacementKind, GoalTeamMask, MG42_OVERHEAT_PAUSE_THRESHOLD,
    MG42_OVERHEAT_RESUME_THRESHOLD, explosive_spawnflags, toi_spawnflags,
};
