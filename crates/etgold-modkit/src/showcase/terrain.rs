//! Iron Valley terrain synthesis: a deterministic organic height grid (domain-warped fBm,
//! ridged multifractal ridges, designed hills, perimeter mountains, a meandering river channel)
//! with flattened HQ / village / objective pads, graded vehicle roads with bridges, and building
//! plots placed along the roads.
//!
//! Everything is computed once on the global `769 × 769` sample grid (`64`-unit spacing) that
//! the `4 × 4` heightfield tiles are cut from, so tile borders are seamless by construction and
//! every placement query samples exactly the terrain the client and server collide with.

mod grid;
mod roads;
mod settlements;
mod synthesis;

#[cfg(test)]
pub(super) use grid::RIVER_BEACHES;
pub(super) use grid::{
    Crossing, CrossingKind, FLOODPLAIN_Z, GRID_N, Obb, RIVER_BED_Z, RIVER_CLEARANCE, RIVER_END_Y,
    RIVER_WATER_END_Y, RIVER_WATER_Z, channel_depth, gully_weight, playable_bounds,
    river_beach_weight, river_carve_weight, river_x, watermill_site,
};
pub(super) use roads::Bridge;
pub(super) use settlements::{
    Crater, Field, HQ_X, Household, Plot, STRONGPOINT_HALF, SiteKind, depot_platform,
    depot_rail_tracks, hq_revetments, site, sites,
};
pub(super) use synthesis::{Terrain, build_terrain};
