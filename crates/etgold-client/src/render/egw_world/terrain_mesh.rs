//! Synchronous terrain tile mesh builders, placeholder eviction meshes, and billboard quads.

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_bsp::{EgwHeightfieldCutoutMask, EgwHeightfieldTile, EgwHeightfieldTileData};

use super::DEFAULT_TERRAIN_SKIRT_DEPTH;
use super::async_terrain::build_terrain_tile_mesh_shared;
use super::terrain_normals::world_terrain_normal;

/// How a terrain tile mesh is built for its bound material, kept across CDLOD rebuilds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TerrainTileStyle {
    /// UV scale (`1.0` = tile-space UVs for full-tile splat textures, larger = tiled texture).
    pub(super) uv_repeat: f32,
    /// Whether the material samples a normal map (the mesh needs tangents).
    pub(super) tangents: bool,
    /// Whether slope/biome vertex tints colour the procedural default material (textured
    /// materials carry their own colour and would only be darkened by the tint).
    pub(super) biome_tint: bool,
}

impl TerrainTileStyle {
    pub(super) fn procedural(tile: &EgwHeightfieldTile) -> Self {
        Self {
            uv_repeat: default_tile_uv_repeat(tile),
            tangents: false,
            biome_tint: true,
        }
    }
}

/// Repeat count of a world-tiled terrain texture across `tile` (one repeat per ~384 units).
pub(super) fn default_tile_uv_repeat(tile: &EgwHeightfieldTile) -> f32 {
    let repeat = tile.tile_size / 384.0;
    if repeat.is_finite() {
        repeat.clamp(4.0, 128.0)
    } else {
        4.0
    }
}

/// Build a Bevy Y-up triangle [`Mesh`] for an `EHF1` terrain tile at `cdlod_level` (`0..=4`),
/// including downward border skirts (`skirt_depth`) to prevent cracks across LOD seams.
#[must_use]
pub fn build_terrain_tile_mesh(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
) -> Mesh {
    build_terrain_tile_mesh_in_world(tile, data, cdlod_level, skirt_depth, &[])
}

/// [`build_terrain_tile_mesh`] with border normals taken through the neighbouring tiles of
/// `world_tiles` ([`super::terrain_normals::world_terrain_normal`]), so adjacent tiles share
/// identical normals along their common edge and no lighting seam shows at tile boundaries.
#[must_use]
pub fn build_terrain_tile_mesh_in_world(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
) -> Mesh {
    build_terrain_tile_mesh_with_cutout(tile, data, cdlod_level, skirt_depth, world_tiles, None)
}

/// [`build_terrain_tile_mesh_in_world`] with an optional `ECM1` heightfield cutout mask so
/// punched underground bunker and tunnel entrance cells emit zero terrain triangles or skirt
/// curtains.
#[must_use]
pub fn build_terrain_tile_mesh_with_cutout(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
) -> Mesh {
    build_terrain_tile_mesh_shared(
        tile,
        data,
        cdlod_level,
        skirt_depth,
        false,
        false,
        1.0,
        cutout_mask,
        |u, v| world_terrain_normal(tile, data, u, v, world_tiles),
    )
}

/// Build a UV-tiled (and, for the procedural material, slope-tinted) Bevy Y-up terrain tile
/// [`Mesh`] at `cdlod_level` (`0..=4`), omitting cells marked in `cutout_mask`.
#[must_use]
pub(super) fn build_styled_terrain_tile_mesh(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    style: TerrainTileStyle,
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
) -> Mesh {
    build_terrain_tile_mesh_shared(
        tile,
        data,
        cdlod_level,
        DEFAULT_TERRAIN_SKIRT_DEPTH,
        style.tangents,
        style.biome_tint,
        style.uv_repeat,
        cutout_mask,
        |u, v| world_terrain_normal(tile, data, u, v, world_tiles),
    )
}

/// Minimal placeholder mesh assigned to evicted terrain tiles so GPU vertex/index buffers are
/// freed immediately: one degenerate (zero-area, never rasterised) triangle, because the render
/// mesh allocator warns about meshes without vertices.
#[must_use]
pub(super) fn empty_placeholder_mesh() -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]; 3]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0_f32; 2]; 3]);
    mesh.insert_indices(Indices::U16(vec![0, 1, 2]));
    mesh
}

/// Build an upright billboard impostor quad (`width × height` Quake units, bottom-anchored at
/// `y = 0`, facing `+Z` in Bevy Y-up space) for distant props.
#[must_use]
pub fn build_impostor_quad_mesh(width: f32, height: f32) -> Mesh {
    let hw = width.max(1.0) * 0.5;
    let h = height.max(1.0);
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![[-hw, 0.0, 0.0], [hw, 0.0, 0.0], [hw, h, 0.0], [-hw, h, 0.0]],
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; 4]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
    );
    mesh.insert_indices(Indices::U16(vec![0, 1, 2, 0, 2, 3]));
    mesh
}

/// Test helper building a single cover brush hull via
/// [`super::props::build_chunked_cover_brush_meshes`].
#[cfg(test)]
pub(super) fn brush_mesh(brush: &etgold_bsp::EgwCollisionBrush) -> Option<Mesh> {
    super::props::build_chunked_cover_brush_meshes(
        std::slice::from_ref(brush),
        super::props::DEFAULT_COVER_BRUSH_CHUNK_SIZE,
    )
    .into_iter()
    .next()
    .map(|chunk| chunk.mesh)
}
