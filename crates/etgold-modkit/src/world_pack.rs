//! Data-driven ETGold World (`.egw`) pack compilation and `.pk3` assembly.
//!
//! When `pack.toml` defines a `[world]` table, [`assemble_world_pack`] validates all local asset
//! references, compiles the TrenchBroom `.map`, `EHF1` heightfield tiles, `col_*` prop collision
//! hulls (including stock-model proxies), and companion `.egwsurf` surfaces, and packages runtime
//! `.glb` props, LODs, splat maps, textures, shaders, levelshots, and `CREDITS.md` while skipping
//! Blender authoring sources (`.blend`, `.blend1`, ...).

mod assemble;
mod features;
#[cfg(test)]
mod tests;
mod validate;

pub(crate) use assemble::assemble_world_pack;
pub use assemble::build_terrain_preview_for_pack;
pub(crate) use validate::{clean_pack_path, is_allowed_stock_path};
