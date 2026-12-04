//! Native Z-up collision world for ETGold World (`.egw`) large-scale maps.
//!
//! Combines a uniform 2D spatial grid broadphase over convex collision brushes, exact Z-up
//! heightfield terrain tiles, inline brush submodels (`*1`, `*2`, ...), reference-counted
//! area-portal connectivity, and dynamic linked entities. Implements both
//! [`crate::collision_world::CollisionWorld`] and [`crate::pmove::PmoveWorld`] so `bg_pmove` runs
//! identically on server and client prediction.

mod brush;
mod grid;
mod heightfield;
mod prefab;
mod splat;
mod world;

#[cfg(test)]
mod tests;

#[cfg(test)]
use brush::EgwTraceWork;
#[cfg(test)]
use heightfield::EgwHeightfieldCollider;

pub use heightfield::EgwHeightfieldData;
pub use prefab::EgwBspPrefabCollider;
pub use splat::{ESL_MAGIC, EgwTileSplatLayers, MAX_SPLAT_LAYER_DIM};
pub use world::EgwCollisionWorld;
