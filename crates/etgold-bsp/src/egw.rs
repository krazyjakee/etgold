//! ETGold World (`.egw`) large-scale map manifest and `EHF1` 16-bit heightfield format.
//!
//! This module is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed
//! Z-up `f32`** Quake units (`glam::Vec3`) across all coordinates, bounds, tiles, brushes,
//! instances, and heightfield normals.

mod binary;
mod companions;
mod heightfield;
mod manifest;
mod probes;
mod validation;

#[cfg(test)]
mod tests;

pub use binary::{
    EGWBIN_MAGIC, EGWBIN_VERSION, EgwBinarySidecar, MAX_EGWBIN_BYTES, MAX_EGWBIN_STRING_BYTES,
};

pub use companions::{
    DEFAULT_EGW_SKYBOX_3D_SCALE, DEFAULT_SKYBOX_3D_CLIP_FAR, DEFAULT_SKYBOX_3D_CLIP_NEAR,
    EGW_SKYBOX_3D_FORMAT_VERSION, EGW_SURFACE_FORMAT_VERSION, EgwBrushFace, EgwInlineBrushFace,
    EgwSkybox3d, EgwSkybox3dFog, EgwSurfaceTable, MAX_EGW_SHADER_NAME_LEN, MAX_EGW_SKYBOX_3D_BYTES,
    MAX_EGW_SURFACE_BYTES, MAX_EGW_SURFACE_FACES, WORLDSPAWN_BOUNDS_MAXS_KEY,
    WORLDSPAWN_BOUNDS_MINS_KEY, WORLDSPAWN_BOUNDS_MODE_KEY, WORLDSPAWN_BOUNDS_RETURN_SECS_KEY,
    WorldBoundsMode,
};
pub use heightfield::{
    ECM_MAGIC, ECM_VERSION, EHF_MAGIC, EgwHeightfieldCutoutMask, EgwHeightfieldTileData,
    MAX_EGW_CUTOUT_CELLS_DIM, sample_heightfield_surface,
};
pub use manifest::{
    DEFAULT_EGW_GRASS_ALPHA_CUTOFF, DEFAULT_EGW_GRASS_BASE_SHADE, DEFAULT_EGW_GRASS_CARDS,
    DEFAULT_EGW_GRASS_FADE_START, DEFAULT_EGW_GRASS_ROUGHNESS, EGW_FORMAT_VERSION,
    EGW_HARD_COORD_BOUND, EGW_RECOMMENDED_COORD_BOUND, EgwBrushPlane, EgwBspPrefab,
    EgwCollisionBrush, EgwCommandMap, EgwError, EgwGrassLayer, EgwHeightfieldTile, EgwInlineModel,
    EgwInstance, EgwLodEntry, EgwManifest, EgwMaterialRef, EgwPortalArea, EgwProbeVolume,
    EgwSunLight, EgwTerritoryRegion, MAX_EGW_BRUSHES, MAX_EGW_GRASS_CARDS, MAX_EGW_GRASS_LAYERS,
    MAX_EGW_GRASS_MATERIAL_WEIGHTS, MAX_EGW_INLINE_MODELS, MAX_EGW_INSTANCES,
    MAX_EGW_LODS_PER_INSTANCE, MAX_EGW_MANIFEST_BYTES, MAX_EGW_MATERIAL_LAYERS_PER_TILE,
    MAX_EGW_MATERIAL_UV_WORLD_SIZE, MAX_EGW_PLANES_PER_BRUSH, MAX_EGW_PORTAL_AREAS,
    MAX_EGW_PREFABS, MAX_EGW_PROBE_CELLS, MAX_EGW_TERRITORIES, MAX_EGW_TILE_RESOLUTION,
    MAX_EGW_TILES, MIN_EGW_GRASS_ALPHA_CUTOFF, MIN_EGW_MATERIAL_UV_WORLD_SIZE,
};
pub use probes::{EPV_MAGIC, EPV_VERSION, EgwProbeCell, EgwProbeGrid};

use manifest::resolve_egw_vfs_path;

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_f32_le(bytes: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

impl crate::BspMap {
    /// Geometry-free IBSP stand-in for an ETGold World so BSP-keyed client systems (cgame map
    /// entities, spawn lookup, loading-state gates) run unchanged on `.egw` maps.
    ///
    /// Carries the manifest's entity string and the clip-model bounds of `EgwCollisionWorld`
    /// (`*0` = world bounds, `*1..` = inline brush models); faces, brushes, PVS and lightgrid stay
    /// empty — collision comes from the EGW world and rendering from the terrain/prop meshes.
    #[must_use]
    pub fn from_egw_manifest(manifest: &EgwManifest) -> Self {
        use glam::Vec3;

        use crate::types::{
            BSP_MAGIC, BSP_VERSION, BspModel, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let mut entities = crate::parse_entities(&manifest.entity_string).unwrap_or_else(|err| {
            tracing::warn!(map = %manifest.name, %err, "malformed .egw entity string");
            Vec::new()
        });
        if let Some(cm) = &manifest.command_map {
            // W:ET worldspawn `mapcoordsmins` is top-left (min X, max Y) and `mapcoordsmaxs` is
            // bottom-right (max X, min Y) so North (+Y) maps to the top of the command map.
            let mins_str = format!("{} {}", cm.world_mins_xy[0], cm.world_maxs_xy[1]);
            let maxs_str = format!("{} {}", cm.world_maxs_xy[0], cm.world_mins_xy[1]);
            if let Some(ws) = entities
                .iter_mut()
                .find(|e| e.classname() == Some("worldspawn"))
            {
                if !ws
                    .properties
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("mapcoordsmins"))
                {
                    ws.properties.insert("mapcoordsmins".to_owned(), mins_str);
                }
                if !ws
                    .properties
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("mapcoordsmaxs"))
                {
                    ws.properties.insert("mapcoordsmaxs".to_owned(), maxs_str);
                }
            } else {
                let mut properties = std::collections::HashMap::new();
                properties.insert("classname".to_owned(), "worldspawn".to_owned());
                properties.insert("mapcoordsmins".to_owned(), mins_str);
                properties.insert("mapcoordsmaxs".to_owned(), maxs_str);
                entities.insert(0, crate::BspEntity { properties });
            }
        }
        let model = |mins: [f32; 3], maxs: [f32; 3]| {
            let (lo, hi) = (Vec3::from_array(mins), Vec3::from_array(maxs));
            BspModel {
                mins: lo.min(hi),
                maxs: lo.max(hi),
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 0,
            }
        };
        let mut models = Vec::with_capacity(1 + manifest.inline_models.len());
        models.push(model(manifest.world_mins, manifest.world_maxs));
        models.extend(manifest.inline_models.iter().map(|m| model(m.mins, m.maxs)));
        Self {
            header: crate::types::BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities,
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models,
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        }
    }
}
