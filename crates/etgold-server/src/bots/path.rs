//! Tiled A* polygon pathfinding and Simple Stupid Funnel Algorithm (SSFA) string-pulling over
//! [`etgold_bsp::EgwNavMesh`] in native id Tech 3 right-handed Z-up coordinates.
//!
//! Supports intra-tile and cross-tile [`etgold_bsp::NavLink`] portals plus
//! [`etgold_bsp::NavOffMeshLink`] transitions, configurable [`PathFilter`] area masks and clearance
//! radii, runtime [`DynamicNavState`] gates, and hard A* node-expansion caps so untrusted
//! navmeshes never stall a server tick.

mod astar;
mod filter;
mod funnel;

pub(crate) use astar::find_routed_path_with_scratch;
pub use astar::{
    AStarScratch, OffMeshAdjacencyIndex, find_nearest_passable_poly, find_path,
    find_path_allowing_partial, find_path_allowing_partial_with_index,
    find_path_with_options_scratch, find_routed_path, find_routed_path_with_index,
};
pub use filter::{
    AreaCostWeights, BotTeam, DEFAULT_INFANTRY_CLEARANCE, DEFAULT_MAX_PATH_EXPANSIONS,
    DEFAULT_NAV_SNAP_DISTANCE, DEFAULT_VEHICLE_CLEARANCE, DynamicGateKind, DynamicNavState,
    NavPath, NavWaypoint, PathFilter,
};
