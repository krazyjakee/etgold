//! `pack.toml` manifest (see `mods/README.md` for the reference).

use std::path::{Component, Path, PathBuf};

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

pub(crate) fn clean_pack_path(pack_dir: &Path, rel: &Path) -> PathBuf {
    let mut out = pack_dir.to_path_buf();
    for c in rel.components() {
        if let Component::Normal(part) = c {
            out.push(part);
        }
    }
    out
}

pub(crate) fn is_allowed_stock_path(vfs_path: &str, allow_stock_paths: &[String]) -> bool {
    let lower = vfs_path.to_ascii_lowercase();
    allow_stock_paths.iter().any(|allowed| {
        let allowed_lower = allowed.to_ascii_lowercase();
        if allowed_lower.ends_with('/') {
            lower.starts_with(&allowed_lower)
        } else {
            lower == allowed_lower
        }
    })
}
