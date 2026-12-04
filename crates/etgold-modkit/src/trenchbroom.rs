//! TrenchBroom `.map` (Quake 3 / Valve 220) brush & entity parser and glTF 2.0 terrain preview
//! `.glb` writer for ETGold World (`.egw`) authoring.
//!
//! All parsed `.map` geometry stays strictly in id Tech 3 `+Z`-up coordinates (`glam::Vec3`).
//! Terrain preview `.glb` output converts `(x, y, z) -> (x, z, -y)` to glTF `+Y`-up space so
//! TrenchBroom's model loader renders the heightfield aligned with the editor grid.

mod map_parser;
mod terrain_glb;
mod tex_proj;

#[cfg(test)]
mod tests;

pub use map_parser::{
    MAX_MAP_BRUSHES, MAX_MAP_ENTITIES, MAX_PLANES_PER_BRUSH, MapBrush, MapEntity, MapPlane,
    parse_trenchbroom_map,
};
pub use terrain_glb::{
    DEFAULT_PREVIEW_RESOLUTION, MAX_PREVIEW_RESOLUTION, TerrainPreviewTile,
    build_multi_tile_terrain_preview_glb, build_terrain_preview_glb,
};
pub use tex_proj::{TexProjection, quake_texture_projection};
