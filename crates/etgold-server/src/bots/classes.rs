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
    CovertOpsBrain, CovertOpsSkillInput, CovertOpsTickInput, EnemyCorpseInfo,
    SATCHEL_SAFE_DISTANCE, SMOKE_BOMB_MAX_RANGE, SMOKE_BOMB_THROW_SPEED, SatchelPhase,
    SmokeZoneTarget, SnipeSpot, SnipeStance, TeamDoorTarget, scoped_variant_for_sniper,
    solve_smoke_throw_aim,
};
pub use engineer::{
    DYNAMITE_SAFE_DISTANCE, DynamitePhase, EnemyDynamiteInfo, EngineerBrain, EngineerSkillInput,
    EngineerTickInput, HitboxBounds, LandmineOpportunity, PlantObjectiveInfo,
    RIFLE_GRENADE_FF_RADIUS, RIFLE_GRENADE_MAX_RANGE, RIFLE_GRENADE_MIN_RANGE,
    RIFLE_GRENADE_SPEED, RepairTargetInfo, RepairTargetKind, RifleGrenadeTarget,
    compute_hitbox_work_aim, solve_rifle_grenade_aim,
};
pub use field_ops::{
    AIRSTRIKE_MAX_THROW_RANGE, AIRSTRIKE_MIN_SELF_DIST, AIRSTRIKE_THROW_SPEED, ARTILLERY_MAX_RANGE,
    AirstrikeSpot, AmmoAllyInfo, ArtillerySpot, ArtilleryTargetKind, FIRE_SUPPORT_FF_RADIUS,
    FieldOpsBrain, FieldOpsSkillInput, FieldOpsTickInput, FireSupportTarget, PriorityAmmoAlly,
    solve_airstrike_throw_aim,
};
pub use medic::{
    MEDIC_HEAL_STANDOFF, MEDIC_POCKET_HEAL_RADIUS, MEDIC_REVIVE_SEARCH_RADIUS,
    MEDIC_REVIVE_STANDOFF, MedicAllyInfo, MedicAllyRole, MedicBrain, MedicSkillInput,
    MedicTickInput, PocketMedicAllyInfo, medic_standoff_point,
};
pub use soldier::{
    FLAMETHROWER_MAX_RANGE, FLAMETHROWER_STREAM_SPEED, FlamerTarget, MOBILE_MG_HALF_ARC_DEG,
    MORTAR_FF_SPLASH_RADIUS, MORTAR_MAX_RANGE, MORTAR_MIN_SAFE_RANGE, MobileMgSpot,
    MortarFireMission, PANZER_MAX_RANGE, PANZER_MIN_SAFE_RANGE, PANZER_PRECHARGE_SEC,
    PANZER_ROCKET_SPEED, PanzerTarget, SoldierBrain, SoldierSkillInput, SoldierTickInput,
    compute_panzer_precharge_aim,
};
