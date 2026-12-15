//! Versioned, bounded binary tiled navigation mesh format (`ENAV1`, `maps/<name>.egwnav`).
//!
//! This module is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed
//! Z-up `f32`** Quake units (`glam::Vec3`) across all tile bounds, convex polygons, portal links,
//! off-mesh connections, and spatial queries.

mod codec;
mod query;
mod types;

#[cfg(test)]
mod tests;

pub use query::{NavTileWindow, aabb_distance_squared, closest_point_on_poly};
pub use types::{
    ENAV_FORMAT_VERSION, ENAV_MAGIC, EgwNavMesh, MAX_NAV_BYTES, MAX_NAV_LINKS_PER_TILE,
    MAX_NAV_OFFMESH_LINKS, MAX_NAV_POLYS_PER_TILE, MAX_NAV_TILES, MAX_NAV_VERTS_PER_POLY,
    MAX_NAV_VERTS_PER_TILE, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DROP,
    NAV_AREA_DYNAMIC_GATE, NAV_AREA_GATE_ID_MASK, NAV_AREA_GATE_ID_SHIFT, NAV_AREA_JUMP_PAD,
    NAV_AREA_KNOWN_MASK, NAV_AREA_LADDER, NAV_AREA_MINEABLE, NAV_AREA_OUTDOOR, NAV_AREA_PRONE,
    NAV_AREA_ROAD_VEHICLE, NAV_AREA_STAIR, NAV_AREA_TELEPORT, NAV_AREA_WALKABLE, NAV_AREA_WATER,
    NavLink, NavMeshError, NavOffMeshLink, NavPoly, NavPolyRef, NavPolyVerts, NavTile,
    nav_area_gate_id, nav_area_with_gate_id,
};
