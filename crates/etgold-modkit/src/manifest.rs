//! `pack.toml` manifest (see `mods/README.md` for the reference).

mod schema;
#[cfg(test)]
mod tests;
mod validate;

pub use schema::{
    DEFAULT_WORLD_BOUNDS_RETURN_TIMEOUT_SECS, DEFAULT_WORLD_LOD1_DISTANCE, Face,
    MAX_WORLD_BOUNDS_RETURN_TIMEOUT_SECS, MAX_WORLD_VEHICLES, Manifest, ModelEntry, PackInfo,
    TextureFormat, WorldBoundsConfig, WorldBoundsMode, WorldGrassSpec, WorldHeightmapSpec,
    WorldInstanceSpec, WorldLodSpec, WorldMaterialSpec, WorldScatterPropSpec, WorldScatterSpec,
    WorldSpec, WorldSunSpec, WorldTerritorySpec, WorldTileSpec, WorldVehicleSpec,
};
pub(crate) use validate::check_pk3_path;
