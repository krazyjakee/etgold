//! Pure-Rust Territory / Frontline / Conquest large-scale objective mode engine.
//!
//! This module is 100% Bevy-free and operates strictly in native id Tech 3 **right-handed Z-up
//! `f32`** Quake units (`glam::Vec3`).

mod engine;
mod fireteam;
#[cfg(test)]
mod tests;
mod types;
mod wire;

pub use engine::TerritoryEngine;
pub use etgold_net::territory::*;
pub use fireteam::{ExpandedFireteamManager, NativeFireteam};
pub use types::{
    CapturePointDef, CapturePointState, DEFAULT_CAPTURE_POINT_HEIGHT, DEFAULT_CAPTURE_POINT_RADIUS,
    ForwardSpawnState, MatchOutcome, PlayerPresence, RegionCaptureRule, RegionSpawnPoint,
    SpawnOption, SpawnOptionKind, SquadRallyPoint, TerritoryClientSync, TerritoryConfig,
    TerritoryError, TerritoryEvent, TerritoryRegionDef, TerritoryRegionState, TerritorySpawnChoice,
    WinReason,
};
pub use wire::{
    DEFAULT_TERRITORY_SMOOTH_CONFIGSTRING_INTERVAL_MS, REGION_EXT_FLAG_INACTIVE, TerritoryWireMeta,
    TerritoryWireRegion, decode_wire_regions, parse_territory_meta_wire, region_def_from_egw,
    team_from_wire, team_to_wire,
};

use crate::config::CLASSIC_MAX_GAMETYPE;

const _: () = assert!(
    GT_WOLF_TERRITORY > CLASSIC_MAX_GAMETYPE
        && GT_WOLF_FRONTLINE > CLASSIC_MAX_GAMETYPE
        && GT_WOLF_CONQUEST > CLASSIC_MAX_GAMETYPE,
    "Native territory gametypes must be strictly above CLASSIC_MAX_GAMETYPE"
);
