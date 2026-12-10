//! W:ET team class & heavy-weapon balancer plus state machines for all five classes:
//! Medic, Field Ops, Engineer, Soldier, and Covert Ops.
//!
//! Pure Rust (Bevy-free) in native id Tech 3 right-handed Z-up Quake units (`glam::Vec3`).

mod balancer;
mod covert_ops;
mod engineer;
mod field_ops;
mod medic;
mod soldier;

#[cfg(test)]
mod tests;

pub use balancer::{
    ActiveHeavyCounts, BotLoadoutSelection, ClassAction, ClassManager, ClassQuotaRule,
    StageObjectiveDemand, TeamClassLimits, TeamRosterCounts, TeamWeaponLimits,
    choose_balanced_class, select_bot_loadout,
};
pub use covert_ops::{
    CovertOpsBrain, CovertOpsTickInput, EnemyCorpseInfo, SATCHEL_SAFE_DISTANCE, SatchelPhase,
};
pub use engineer::{
    DYNAMITE_SAFE_DISTANCE, DynamitePhase, EnemyDynamiteInfo, EngineerBrain, EngineerTickInput,
    LandmineOpportunity, PlantObjectiveInfo, RepairTargetInfo,
};
pub use field_ops::{
    AmmoAllyInfo, FIRE_SUPPORT_FF_RADIUS, FieldOpsBrain, FieldOpsTickInput, FireSupportTarget,
};
pub use medic::{MedicAllyInfo, MedicBrain, MedicTickInput};
pub use soldier::{FLAMETHROWER_MAX_RANGE, MOBILE_MG_HALF_ARC_DEG, SoldierBrain, SoldierTickInput};
