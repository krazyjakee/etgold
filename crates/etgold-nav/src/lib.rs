//! Shared Bevy-free `ENAV1` tiled navigation mesh baker for ETGold Worlds (`.egw`) and
//! Wolfenstein: Enemy Territory IBSP v47 (`.bsp`) maps.
//!
//! All rasterization, convex polygon merging, portal linking, clearance computation, and off-mesh
//! link generation stay strictly in native id Tech 3 **right-handed Z-up `f32`** Quake units
//! (`glam::Vec3`) using exact W:ET `bg_pmove` hull dimensions (`radius = 18`, `STEPSIZE = 18`,
//! standing `72`, crouched `48`, prone `40`).

pub mod bsp;
pub mod config;
pub mod egw;
pub mod goals_gm;
mod grid;
pub mod offmesh;
pub mod poly_builder;
pub mod way;

#[cfg(test)]
mod tests;

pub use bsp::{
    bake_bsp_navmesh, bake_bsp_navmesh_bytes, bake_bsp_navmesh_from_world, bsp_cache_crc,
    extract_bsp_entity_lump,
};
pub use config::{
    DEFAULT_AGENT_CROUCH_HEIGHT, DEFAULT_AGENT_HEIGHT, DEFAULT_AGENT_PRONE_HEIGHT,
    DEFAULT_AGENT_RADIUS, DEFAULT_BSP_CELL_SIZE, DEFAULT_CELL_SIZE, DEFAULT_MAX_AUTO_TILE_SIZE,
    DEFAULT_MAX_CELLS_PER_TILE_AXIS, DEFAULT_MAX_DROP_HEIGHT, DEFAULT_MAX_STAIR_LINK_HEIGHT,
    DEFAULT_MAX_TOTAL_COLUMNS, DEFAULT_MAX_TOTAL_POLYS, DEFAULT_MAX_TOTAL_SPANS,
    DEFAULT_MIN_WALK_NORMAL, DEFAULT_NAV_TILE_SIZE, DEFAULT_STEP_HEIGHT, DEFAULT_VEHICLE_CLEARANCE,
    DEFAULT_VEHICLE_MIN_NORMAL, NavBakeBudget, NavBakeConfig, NavBakeError, NavBakeReport,
    SERVER_AUTOBAKE_MAX_COLUMNS, SERVER_AUTOBAKE_MAX_POLYS, SERVER_AUTOBAKE_MAX_SPANS,
    SERVER_AUTOBAKE_MAX_TIME_MS,
};
pub use egw::{
    bake_egw_navmesh, bake_egw_navmesh_with_cutouts_and_road_surface,
    bake_egw_navmesh_with_road_surface,
};
pub use poly_builder::NavMeshStats;
pub use way::{
    DEFAULT_WAY_ASTAR_EXPANSIONS, MAX_CONNECTIONS_PER_WAYPOINT, MAX_PROPERTIES_PER_WAYPOINT,
    MAX_WAY_BYTES, MAX_WAY_FLAG_ENTRIES, MAX_WAY_STRING_LEN, MAX_WAY_VERSION, MAX_WAYPOINTS,
    MIN_WAY_VERSION, WayConnection, WayDynamicGate, WayEnrichConfig, WayEnrichReport, WayError,
    WayGateKind, WayGraph, WayPath, WayPathFilter, WayPathNode, WaySearchScratch, WayWaypoint,
    enrich_navmesh_with_way, find_way_path, find_way_path_with_scratch, way_flags,
};
