//! TrenchBroom `.map` (Quake 3 / Valve 220) brush & entity parser and glTF 2.0 terrain preview
//! `.glb` writer for ETGold World (`.egw`) authoring.
//!
//! All parsed `.map` geometry stays strictly in id Tech 3 `+Z`-up coordinates (`glam::Vec3`).
//! Terrain preview `.glb` output converts `(x, y, z) -> (x, z, -y)` to glTF `+Y`-up space so
//! TrenchBroom's model loader renders the heightfield aligned with the editor grid.

use etgold_bsp::{BspEntity, parse_vec3};
use glam::Vec3;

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

/// Accept explicit bounds, then origin with size or radius, in that order.
pub(crate) fn entity_aabb(ent: &BspEntity) -> Option<(Vec3, Vec3)> {
    if let (Some(mins), Some(maxs)) = (
        ent.get("mins").and_then(parse_vec3),
        ent.get("maxs").and_then(parse_vec3),
    ) && mins.is_finite()
        && maxs.is_finite()
        && mins.x < maxs.x
        && mins.y < maxs.y
        && mins.z < maxs.z
    {
        return Some((mins, maxs));
    }
    let origin = ent.origin().filter(|p| p.is_finite())?;
    if let Some(size) = ent
        .get("size")
        .and_then(parse_vec3)
        .filter(|s| s.is_finite() && s.x > 0.0 && s.y > 0.0 && s.z > 0.0)
    {
        let half = size * 0.5;
        return Some((origin - half, origin + half));
    }
    let radius = ent
        .get_f32("radius")
        .filter(|r| r.is_finite() && *r > 0.0)?;
    let half = Vec3::splat(radius);
    Some((origin - half, origin + half))
}
