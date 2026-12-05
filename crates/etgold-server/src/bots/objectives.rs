//! Autonomous Territory, Frontline, and Conquest objective AI for native `etgold-server` bots.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`). Drives coherent
//! frontline battles, supply-line choke defense, dynamic attack/defense squad splitting, optimal
//! spawn selection, Engineer forward-spawn construction & sabotage, anti-clump capture-point cover
//! spreading, fixed MG42 / overwatch / landmine sector defense, and Field Ops / Mortar fire
//! support purely from live [`crate::territory::TerritoryEngine`] state.

mod director;
mod egw_director;
mod scoring;

#[cfg(test)]
mod egw_tests;
#[cfg(test)]
mod tests;

pub use director::TerritoryStrategicDirector;
pub use egw_director::{
    EgwObjectiveAssignment, EgwObjectiveDirective, EgwObjectiveDirector, EgwObjectiveMap,
    EgwObjectiveSpec, ObjectiveTeamPosture,
};
pub use scoring::{
    BotObjectiveAssignment, BotStrategicProfile, DefenseAssetKind, EnemyClusterHint,
    FIRE_SUPPORT_MIN_CLUSTER, HostileSpawnKind, ObjectiveDirectiveKind, SectorDefenseAsset,
    SectorPriority, SpawnSelection, SupplyChokeInfo, TacticalRole, compute_capture_spread_slot,
    compute_offense_ratio, detect_supply_choke_sectors, detect_supply_reconnection_targets,
    score_team_sectors, select_optimal_spawn,
};
