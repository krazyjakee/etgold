//! ETGold World (`.egw`) map compiler and original **Tank Arena** test map generator (issue #52).
//!
//! Compiles TrenchBroom `.map` files (brushes, `col_*` hulls, inline `*N` models, entities),
//! 16-bit heightfield tiles (`EHF1`), and glTF prop placements into a validated `.egw` manifest,
//! terrain preview `.glb`, and optional `.pk3` archive.
//!
//! Prop collision (#84): every instance whose `.glb` is available at compile time
//! ([`WorldCompileInput::model_sources`] or a file under
//! [`WorldCompileInput::model_search_dirs`]) contributes one convex, invisible (`SURF_NODRAW`)
//! `CONTENTS_SOLID` brush per primitive of each glTF node named `col_*`, transformed by the
//! instance origin, angles and scale. See [`crate::prop_collision`] for the full convention.
//! World brushes get axial bevel planes so axis-aligned box traces stay exact.
//!
//! Brush surfaces (#138): worldspawn brush faces with a real shader (not `common/*`, caulk,
//! clip, `col_*`, …) and Quake 3 / Valve 220 texture parameters are written to the
//! `maps/<name>.egwsurf` companion ([`EgwSurfaceTable`]: shader + texel-space projection per
//! face), which the client uses to draw them with their Q3 shaders.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use etgold_bsp::{
    EGW_FORMAT_VERSION, EGW_HARD_COORD_BOUND, EGW_SURFACE_FORMAT_VERSION, EgwBrushFace,
    EgwBrushPlane, EgwCollisionBrush, EgwCommandMap, EgwGrassLayer, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwInlineModel, EgwInstance, EgwLodEntry, EgwManifest, EgwMaterialRef,
    EgwProbeVolume, EgwSunLight, EgwSurfaceTable, EgwTerritoryRegion, MAX_EGW_BRUSHES,
    MAX_EGW_INSTANCES, MAX_EGW_PLANES_PER_BRUSH, MAX_EGW_TERRITORIES,
};
use etgold_physics::{CONTENTS_SOLID, CONTENTS_WATER, SURF_GRASS, SURF_GRAVEL, SURF_NODRAW};
use glam::Vec3;

use crate::scatter::ScatterExclusions;
use crate::trenchbroom::{
    DEFAULT_PREVIEW_RESOLUTION, MapBrush, MapEntity, TerrainPreviewTile,
    build_multi_tile_terrain_preview_glb, parse_trenchbroom_map,
};
use crate::vehicles::build_all_vehicle_glbs;
use crate::{BuildReport, EntrySource, ModkitError, write_pk3};

/// Source heightfield input for [`compile_world`].
#[derive(Debug, Clone)]
pub struct HeightfieldTileInput {
    /// World-space XY origin (`[x, y]`) in Z-up Quake units.
    pub origin_xy: [f32; 2],
    /// Side length of this square tile in Quake units.
    pub tile_size: f32,
    /// Minimum Z elevation mapped to `0`.
    pub min_z: f32,
    /// Maximum Z elevation mapped to `u16::MAX`.
    pub max_z: f32,
    /// Sample grid resolution along X and Y (`resolution * resolution` samples).
    pub resolution: u32,
    /// 16-bit height samples in row-major order.
    pub samples: Vec<u16>,
    /// Combined `SURF_*` flags reported on terrain hits.
    pub surface_flags: u32,
    /// Optional splat mask VFS path.
    pub splat_path: Option<String>,
    /// Ordered terrain splat material layers.
    pub material_layers: Vec<String>,
}

/// Complete compilation inputs for [`compile_world`].
#[derive(Debug, Clone)]
pub struct WorldCompileInput {
    /// Map stem (e.g. `"tank_arena"`).
    pub name: String,
    /// Optional TrenchBroom `.map` source text (for `col_*` hulls, inline `*N` models, entities).
    pub trenchbroom_map: Option<String>,
    /// Heightfield terrain tiles to encode as `EHF1`.
    pub heightfields: Vec<HeightfieldTileInput>,
    /// Static glTF 2.0 prop instances.
    pub instances: Vec<EgwInstance>,
    /// Directional sun light parameters.
    pub sun: EgwSunLight,
    /// Optional command map projection.
    pub command_map: Option<EgwCommandMap>,
    /// Material references (KTX2 BC7/BC5 + TGA/PNG/JPG fallback).
    pub materials: Vec<EgwMaterialRef>,
    /// Optional VFS path to world-aligned RGBA grass mask (`R`=growth, `G`=edge, `B`=moisture).
    pub grass_mask_path: Option<String>,
    /// Procedural GPU grass layers rendered over heightfield tiles.
    pub grass_layers: Vec<EgwGrassLayer>,
    /// Whether to emit a TrenchBroom terrain preview `.glb` covering all heightfield tiles.
    pub generate_preview_glb: bool,
    /// Prop `.glb` bytes available at compile time, keyed by VFS path (e.g. generated models
    /// that are packaged alongside the world). Their `col_*` nodes become instance collision.
    pub model_sources: BTreeMap<String, Vec<u8>>,
    /// Directories searched as `<dir>/<model_path>` for instance `.glb` files missing from
    /// [`Self::model_sources`] (e.g. the `src/` tree of a pack being built).
    pub model_search_dirs: Vec<PathBuf>,
}

/// Compiled `.egw` world output ready to write to disk or package into a `.pk3`.
#[derive(Debug, Clone)]
pub struct CompiledWorld {
    /// Validated `.egw` manifest.
    pub manifest: EgwManifest,
    /// Canonical TOML serialization of `maps/<name>.egw`, with `instances` and
    /// `collision_brushes` moved out to the `maps/<name>.egwbin` sidecar
    /// ([`EgwManifest::to_split_files`]). Refresh it with
    /// [`CompiledWorld::refresh_manifest_toml`] after editing [`Self::manifest`]; the pack
    /// writers serialize from [`Self::manifest`] via [`CompiledWorld::manifest_files`].
    pub manifest_toml: String,
    /// Encoded `EHF1` binary heightfield files `(vfs_path, bytes)`.
    pub heightfield_files: Vec<(String, Vec<u8>)>,
    /// Additional original VFS assets packaged with the world (e.g. vehicle `.glb` models).
    pub extra_files: Vec<(String, Vec<u8>)>,
    /// Optional TrenchBroom terrain preview `.glb` bytes.
    pub preview_glb: Option<Vec<u8>>,
}

impl CompiledWorld {
    /// Re-serialize [`Self::manifest_toml`] (sidecar-split form) after editing the manifest.
    pub fn refresh_manifest_toml(&mut self) -> Result<(), String> {
        self.manifest_toml = self
            .manifest
            .to_split_files()
            .map_err(|e| format!("failed to serialize .egw manifest: {e}"))?
            .0;
        Ok(())
    }

    /// The manifest files to ship, serialized from [`Self::manifest`]: `maps/<name>.egw` (TOML)
    /// and, when the world has instances or collision brushes, the binary
    /// `maps/<name>.egwbin` sidecar holding them.
    pub fn manifest_files(&self) -> Result<Vec<(String, Vec<u8>)>, String> {
        let name = &self.manifest.name;
        let (toml, sidecar) = self
            .manifest
            .to_split_files()
            .map_err(|e| format!("failed to serialize .egw manifest '{name}': {e}"))?;
        let mut files = vec![(format!("maps/{name}.egw"), toml.into_bytes())];
        if let Some(bin) = sidecar {
            files.push((EgwManifest::sidecar_vfs_path(name), bin));
        }
        Ok(files)
    }
}

/// Default `misc_gltf_prop` LOD1 switch distance in Quake units (matches `ETGold.fgd`).
const DEFAULT_MISC_GLTF_LOD1_DIST: f32 = 2048.0;

/// Metadata parsed from the `worldspawn` entity of a TrenchBroom `.map` file (#142, #148).
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct WorldspawnMetadata {
    /// Human-readable map title from `worldspawn.message`.
    pub message: Option<String>,
    /// Directional sunlight vector in Z-up space from `worldspawn.sun_direction`.
    pub sun_direction: Option<[f32; 3]>,
    /// Linear/sRGB `0..1` sunlight color from `worldspawn.sun_color`.
    pub sun_color: Option<[f32; 3]>,
    /// Sunlight intensity multiplier from `worldspawn.sun_intensity`.
    pub sun_intensity: Option<f32>,
    /// Linear/sRGB `0..1` ambient color from `worldspawn.ambient_color`.
    pub ambient_color: Option<[f32; 3]>,
    /// Command map VFS path (or `"auto"`) from `worldspawn.egw_command_map`.
    pub egw_command_map: Option<String>,
}

impl WorldspawnMetadata {
    /// Overrides fields on `base` with any lighting values present in `worldspawn`.
    #[must_use]
    pub(crate) fn apply_sun_defaults(&self, base: &EgwSunLight) -> EgwSunLight {
        EgwSunLight {
            direction: self.sun_direction.unwrap_or(base.direction),
            color: self.sun_color.unwrap_or(base.color),
            intensity: self.sun_intensity.unwrap_or(base.intensity),
            ambient: self.ambient_color.unwrap_or(base.ambient),
        }
    }
}

/// Metadata, `misc_gltf_prop` instances, and scatter exclusions parsed from a TrenchBroom `.map`.
#[derive(Debug, Default, Clone)]
pub(crate) struct MapInspection {
    /// Lighting, title, and command-map defaults from `worldspawn`.
    pub(crate) meta: WorldspawnMetadata,
    /// `misc_gltf_prop` instances placed in the `.map`.
    pub(crate) instances: Vec<EgwInstance>,
    /// Worldspawn/inline brush footprints and spawn/vehicle origins for `[[world.scatter]]`.
    pub(crate) exclusions: ScatterExclusions,
}

fn is_scatter_exclusion_entity(classname: &str) -> bool {
    let lower = classname.to_ascii_lowercase();
    lower.starts_with("info_player_") || lower.starts_with("team_ctf_") || lower == "vehicle_spawn"
}

fn is_non_solid_brush_entity(classname: &str) -> bool {
    let lower = classname.to_ascii_lowercase();
    lower == "territory_region"
        || lower == "territory_capture_point"
        || lower == "func_terrain_cutout"
        || lower == "func_portal_area"
        || lower == "func_interior_probe"
        || lower.starts_with("trigger_")
}

fn is_volume_marker_entity(classname: &str) -> bool {
    let lower = classname.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "func_terrain_cutout"
            | "trigger_terrain_cutout"
            | "func_portal_area"
            | "func_interior_probe"
    )
}

/// Parses `worldspawn` metadata, `misc_gltf_prop` instances, and scatter exclusions from a
/// TrenchBroom `.map`.
pub(crate) fn inspect_trenchbroom_map(map_text: &str) -> Result<MapInspection, String> {
    let entities = parse_trenchbroom_map(map_text)?;
    let mut inspection = MapInspection::default();
    for (idx, ent) in entities.iter().enumerate() {
        let classname = ent
            .properties
            .get("classname")
            .map(String::as_str)
            .unwrap_or("");
        if classname.eq_ignore_ascii_case("worldspawn") || idx == 0 {
            inspection.meta = parse_worldspawn_metadata(ent)?;
            for brush in &ent.brushes {
                if brush.mins.is_finite() && brush.maxs.is_finite() {
                    inspection
                        .exclusions
                        .brush_aabbs
                        .push(([brush.mins.x, brush.mins.y], [brush.maxs.x, brush.maxs.y]));
                }
            }
        } else if classname.eq_ignore_ascii_case("misc_gltf_prop") {
            if inspection.instances.len() >= MAX_EGW_INSTANCES {
                return Err(format!(
                    "misc_gltf_prop count exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})"
                ));
            }
            let inst = parse_misc_gltf_prop_entity(ent)?;
            inspection
                .exclusions
                .points
                .push([inst.origin[0], inst.origin[1]]);
            inspection.instances.push(inst);
        } else {
            if !ent.brushes.is_empty() && !is_non_solid_brush_entity(classname) {
                for brush in &ent.brushes {
                    if brush.mins.is_finite() && brush.maxs.is_finite() {
                        inspection
                            .exclusions
                            .brush_aabbs
                            .push(([brush.mins.x, brush.mins.y], [brush.maxs.x, brush.maxs.y]));
                    }
                }
            }
            if is_scatter_exclusion_entity(classname)
                && let Some(origin) = ent
                    .properties
                    .get("origin")
                    .and_then(|raw| parse_vec3_prop(raw))
            {
                inspection.exclusions.points.push([origin.x, origin.y]);
            }
        }
    }
    Ok(inspection)
}

/// Compile a [`WorldCompileInput`] into a validated [`CompiledWorld`].
pub fn compile_world(input: &WorldCompileInput) -> Result<CompiledWorld, String> {
    compile_world_with_territories(input, &[], &[], true)
}

/// Compile a [`WorldCompileInput`] with optional manifest-defined territory regions and links.
pub(crate) fn compile_world_with_territories(
    input: &WorldCompileInput,
    extra_territories: &[EgwTerritoryRegion],
    extra_territory_links: &[(String, String)],
    apply_worldspawn_sun: bool,
) -> Result<CompiledWorld, String> {
    let map_name = input.name.trim();
    if map_name.is_empty()
        || map_name.contains('/')
        || map_name.contains('\\')
        || map_name.contains("..")
    {
        return Err(format!("invalid map name '{map_name}'"));
    }

    let mut collision_brushes = Vec::new();
    let mut surface_faces: Vec<EgwBrushFace> = Vec::new();
    let mut inline_models = Vec::new();
    let mut entity_blocks = Vec::new();
    let mut territories = Vec::new();
    let mut instances = input.instances.clone();
    let mut ws_meta = WorldspawnMetadata::default();
    let mut region_index_by_id: BTreeMap<String, usize> = BTreeMap::new();
    let mut raw_links: Vec<(String, String)> = Vec::new();
    let mut raw_capture_points: Vec<String> = Vec::new();
    let mut raw_team_hqs: Vec<(String, String)> = Vec::new();
    let mut world_mins = Vec3::splat(f32::INFINITY);
    let mut world_maxs = Vec3::splat(f32::NEG_INFINITY);

    if let Some(ref map_text) = input.trenchbroom_map {
        let entities = parse_trenchbroom_map(map_text)?;

        for (ent_idx, ent) in entities.iter().enumerate() {
            let classname = ent
                .properties
                .get("classname")
                .map(String::as_str)
                .unwrap_or("");
            let is_worldspawn = classname.eq_ignore_ascii_case("worldspawn") || ent_idx == 0;

            if is_worldspawn {
                ws_meta = parse_worldspawn_metadata(ent)?;
                for brush in &ent.brushes {
                    let compiled = map_brush_to_egw(brush);
                    world_mins = world_mins.min(Vec3::from_array(compiled.mins));
                    world_maxs = world_maxs.max(Vec3::from_array(compiled.maxs));
                    if let Ok(index) = u32::try_from(collision_brushes.len()) {
                        surface_faces.extend(textured_brush_faces(index, brush));
                    }
                    collision_brushes.push(compiled);
                }
                entity_blocks.push(format_entity_block(ent, None));
            } else if classname.eq_ignore_ascii_case("misc_gltf_prop") {
                if instances.len() >= MAX_EGW_INSTANCES {
                    return Err(format!(
                        "instance count exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})"
                    ));
                }
                let inst = parse_misc_gltf_prop_entity(ent)?;
                world_mins = world_mins.min(Vec3::from_array(inst.origin));
                world_maxs = world_maxs.max(Vec3::from_array(inst.origin));
                instances.push(inst);
            } else if classname.eq_ignore_ascii_case("territory_region") {
                let region = parse_territory_region_entity(ent)?;
                if region_index_by_id.contains_key(&region.id) {
                    return Err(format!("duplicate territory_region id '{}'", region.id));
                }
                world_mins = world_mins.min(Vec3::from_array(region.mins));
                world_maxs = world_maxs.max(Vec3::from_array(region.maxs));
                let idx = territories.len();
                region_index_by_id.insert(region.id.clone(), idx);
                territories.push(region);
                entity_blocks.push(format_entity_block(ent, None));
            } else if classname.eq_ignore_ascii_case("territory_link") {
                let link = parse_territory_link_entity(ent)?;
                raw_links.push(link);
                entity_blocks.push(format_entity_block(ent, None));
            } else if classname.eq_ignore_ascii_case("territory_capture_point") {
                let (region_id, bounds) = parse_territory_capture_point_entity(ent)?;
                if let Some((b_mins, b_maxs)) = bounds {
                    world_mins = world_mins.min(b_mins);
                    world_maxs = world_maxs.max(b_maxs);
                }
                raw_capture_points.push(region_id);
                entity_blocks.push(format_capture_point_entity_block(ent, bounds));
            } else if classname.eq_ignore_ascii_case("team_hq") {
                let hq = parse_team_hq_entity(ent)?;
                raw_team_hqs.push(hq);
                entity_blocks.push(format_entity_block(ent, None));
            } else if is_volume_marker_entity(classname) {
                let bounds = compute_entity_brush_bounds(&ent.brushes);
                entity_blocks.push(format_volume_marker_entity_block(ent, bounds));
            } else if !ent.brushes.is_empty() {
                let model_idx = inline_models.len() + 1;
                let mut m_mins = Vec3::splat(f32::INFINITY);
                let mut m_maxs = Vec3::splat(f32::NEG_INFINITY);
                let mut brushes = Vec::with_capacity(ent.brushes.len());
                for brush in &ent.brushes {
                    let compiled = map_brush_to_egw(brush);
                    m_mins = m_mins.min(Vec3::from_array(compiled.mins));
                    m_maxs = m_maxs.max(Vec3::from_array(compiled.maxs));
                    brushes.push(compiled);
                }
                if !m_mins.is_finite() || !m_maxs.is_finite() {
                    m_mins = Vec3::ZERO;
                    m_maxs = Vec3::ZERO;
                }
                world_mins = world_mins.min(m_mins);
                world_maxs = world_maxs.max(m_maxs);
                inline_models.push(EgwInlineModel {
                    mins: m_mins.to_array(),
                    maxs: m_maxs.to_array(),
                    brushes,
                });
                entity_blocks.push(format_entity_block(ent, Some(model_idx)));
            } else {
                entity_blocks.push(format_entity_block(ent, None));
            }
        }
    }

    for region in extra_territories {
        if region_index_by_id.contains_key(&region.id) {
            return Err(format!("duplicate territory_region id '{}'", region.id));
        }
        world_mins = world_mins.min(Vec3::from_array(region.mins));
        world_maxs = world_maxs.max(Vec3::from_array(region.maxs));
        let idx = territories.len();
        region_index_by_id.insert(region.id.clone(), idx);
        territories.push(region.clone());
    }
    raw_links.extend(extra_territory_links.iter().cloned());

    let territory_links = if !territories.is_empty()
        || !raw_links.is_empty()
        || !raw_capture_points.is_empty()
        || !raw_team_hqs.is_empty()
    {
        finalize_territory_graph(
            &mut territories,
            &region_index_by_id,
            &raw_links,
            &raw_capture_points,
            &raw_team_hqs,
        )?
    } else {
        Vec::new()
    };

    // Prop collision: `col_*` glTF nodes of every instance whose model is available now.
    let inline_brushes: usize = inline_models.iter().map(|m| m.brushes.len()).sum();
    let budget = MAX_EGW_BRUSHES.saturating_sub(collision_brushes.len() + inline_brushes);
    let prop = crate::prop_collision::compile_instance_collision(
        &instances,
        &input.model_sources,
        &input.model_search_dirs,
        budget,
    );
    let proxy_budget = budget.saturating_sub(prop.brushes.len());
    let proxy_prop =
        compile_proxy_instance_collision(&instances, &input.model_sources, proxy_budget);
    let prop_brushes = prop.brushes.len() + proxy_prop.brushes.len();
    let prop_skipped = prop.skipped_pieces + proxy_prop.skipped_pieces;
    if prop_brushes > 0 || prop_skipped > 0 {
        tracing::info!(
            brushes = prop_brushes,
            models = prop.models_with_collision + proxy_prop.models_with_collision,
            instances = prop.instances_with_collision + proxy_prop.instances_with_collision,
            skipped = prop_skipped,
            "compiled col_* prop collision"
        );
    }
    for brush in prop.brushes.into_iter().chain(proxy_prop.brushes) {
        world_mins = world_mins.min(Vec3::from_array(brush.mins));
        world_maxs = world_maxs.max(Vec3::from_array(brush.maxs));
        collision_brushes.push(brush);
    }

    let mut tiles = Vec::with_capacity(input.heightfields.len());
    let mut heightfield_files = Vec::with_capacity(input.heightfields.len());

    for (idx, hf) in input.heightfields.iter().enumerate() {
        let expected_samples = (hf.resolution as usize)
            .checked_mul(hf.resolution as usize)
            .ok_or_else(|| "heightfield sample count overflow".to_owned())?;
        if hf.samples.len() != expected_samples {
            return Err(format!(
                "heightfield tile {idx} expected {expected_samples} samples, got {}",
                hf.samples.len()
            ));
        }
        let tile_data = EgwHeightfieldTileData {
            width: hf.resolution,
            height: hf.resolution,
            min_z: hf.min_z,
            max_z: hf.max_z,
            samples: hf.samples.clone(),
        };
        let encoded = tile_data.encode_ehf();
        let height_path = format!("maps/{map_name}/tile_{idx}.ehf");
        heightfield_files.push((height_path.clone(), encoded));

        world_mins = world_mins.min(Vec3::new(hf.origin_xy[0], hf.origin_xy[1], hf.min_z));
        world_maxs = world_maxs.max(Vec3::new(
            hf.origin_xy[0] + hf.tile_size,
            hf.origin_xy[1] + hf.tile_size,
            hf.max_z + 1024.0,
        ));

        tiles.push(EgwHeightfieldTile {
            origin_xy: hf.origin_xy,
            tile_size: hf.tile_size,
            resolution: hf.resolution,
            min_z: hf.min_z,
            max_z: hf.max_z,
            height_path,
            splat_path: hf.splat_path.clone(),
            surface_flags: hf.surface_flags,
            material_layers: hf.material_layers.clone(),
            layer_surface_flags: Vec::new(),
        });
    }

    let preview_glb = if input.generate_preview_glb && !input.heightfields.is_empty() {
        let preview_tiles: Vec<TerrainPreviewTile<'_>> = input
            .heightfields
            .iter()
            .map(|hf| TerrainPreviewTile {
                width: hf.resolution,
                height: hf.resolution,
                min_z: hf.min_z,
                max_z: hf.max_z,
                samples: &hf.samples,
                origin_xy: hf.origin_xy,
                tile_size: hf.tile_size,
            })
            .collect();
        Some(build_multi_tile_terrain_preview_glb(
            &preview_tiles,
            DEFAULT_PREVIEW_RESOLUTION,
        )?)
    } else {
        None
    };

    if !world_mins.is_finite() || !world_maxs.is_finite() {
        world_mins = Vec3::new(-1024.0, -1024.0, -256.0);
        world_maxs = Vec3::new(1024.0, 1024.0, 1024.0);
    }

    let probe_volume = Some(EgwProbeVolume {
        mins: world_mins.to_array(),
        maxs: world_maxs.to_array(),
        cell_size: [1024.0, 1024.0, 512.0],
        probe_data_path: None,
    });

    let sun = if apply_worldspawn_sun && input.sun == EgwSunLight::default() {
        ws_meta.apply_sun_defaults(&input.sun)
    } else {
        input.sun.clone()
    };
    let command_map = match &input.command_map {
        Some(cm) => Some(cm.clone()),
        None => ws_meta
            .egw_command_map
            .as_deref()
            .filter(|p| !p.eq_ignore_ascii_case("auto"))
            .map(|image_path| EgwCommandMap {
                image_path: image_path.to_owned(),
                world_mins_xy: [world_mins.x, world_mins.y],
                world_maxs_xy: [world_maxs.x, world_maxs.y],
            }),
    };

    let entity_string = entity_blocks.join("\n");
    let parsed_entities = etgold_bsp::parse_entities(&entity_string).unwrap_or_default();
    let (portal_areas, bsp_prefabs) =
        crate::probes::extract_portal_areas_and_prefabs(&parsed_entities);

    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        name: map_name.to_owned(),
        world_mins: world_mins.to_array(),
        world_maxs: world_maxs.to_array(),
        navmesh_path: None,
        grass_mask_path: input.grass_mask_path.clone(),
        entity_string,
        territory_links,
        interior_lightmaps: Vec::new(),
        sun,
        probe_volume,
        command_map,
        tiles,
        instances,
        collision_brushes,
        inline_models,
        portal_areas,
        bsp_prefabs,
        territories,
        materials: input.materials.clone(),
        grass_layers: input.grass_layers.clone(),
    };

    // Instances and collision brushes go to the binary `.egwbin` sidecar; the TOML keeps the rest.
    let (manifest_toml, manifest_sidecar) = manifest
        .to_split_files()
        .map_err(|e| format!("failed to serialize .egw manifest: {e}"))?;
    // Re-parse through the bounded runtime loader (TOML + sidecar) to guarantee every cap and
    // coordinate bound holds and the sidecar round-trips.
    let validated = EgwManifest::parse_with_sidecar(&manifest_toml, manifest_sidecar.as_deref())
        .map_err(|e| format!("compiled .egw manifest failed validation: {e}"))?;

    // Render-only brush face shaders and texture projections (#138).
    let mut extra_files = Vec::new();
    if !surface_faces.is_empty() {
        let table = EgwSurfaceTable {
            version: EGW_SURFACE_FORMAT_VERSION,
            faces: surface_faces,
        };
        let text = table
            .to_toml_string()
            .map_err(|e| format!("failed to serialize brush surfaces: {e}"))?;
        EgwSurfaceTable::parse(&text)
            .map_err(|e| format!("compiled brush surfaces failed validation: {e}"))?;
        extra_files.push((EgwSurfaceTable::vfs_path(map_name), text.into_bytes()));
    }

    Ok(CompiledWorld {
        manifest: validated,
        manifest_toml,
        heightfield_files,
        extra_files,
        preview_glb,
    })
}

/// Whether a brush face shader is drawn with its own texture (not a tool / collision shader).
fn is_textured_face_shader(shader: &str) -> bool {
    let lower = shader.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.len() > etgold_bsp::MAX_EGW_SHADER_NAME_LEN {
        return false;
    }
    let tool = lower.starts_with("common/")
        || lower.starts_with("textures/common/")
        || lower.starts_with("col_")
        || lower == "noshader"
        || [
            "caulk", "nodraw", "clip", "trigger", "hint", "skip", "origin",
        ]
        .iter()
        .any(|k| {
            lower
                .rsplit('/')
                .next()
                .is_some_and(|leaf| leaf.contains(k))
        });
    let path_ok = !lower.starts_with('/')
        && !lower.contains('\\')
        && !lower.contains("..")
        && !lower.ends_with('/')
        && !lower.contains(char::is_whitespace);
    !tool && path_ok
}

/// Textured faces of world brush `index` (plane order matches [`map_brush_to_egw`]).
fn textured_brush_faces(index: u32, brush: &MapBrush) -> Vec<EgwBrushFace> {
    brush
        .planes
        .iter()
        .enumerate()
        .filter_map(|(plane, p)| {
            let tex = p.tex?;
            if !is_textured_face_shader(&p.shader) {
                return None;
            }
            Some(EgwBrushFace {
                brush: index,
                plane: u32::try_from(plane).ok()?,
                shader: p.shader.trim().to_owned(),
                s: tex.s,
                t: tex.t,
            })
        })
        .collect()
}

/// Compiles `col_*` proxy `.glb` hulls registered in `sources` for non-`.glb` instances (such as
/// stock `.md3` / `.mdc` models).
fn compile_proxy_instance_collision(
    instances: &[EgwInstance],
    sources: &BTreeMap<String, Vec<u8>>,
    max_brushes: usize,
) -> crate::prop_collision::InstanceCollision {
    let mut cache: BTreeMap<&str, Vec<crate::prop_collision::CollisionHull>> = BTreeMap::new();
    let mut result = crate::prop_collision::InstanceCollision::default();
    for inst in instances {
        let path = inst.model_path.as_str();
        if path.to_ascii_lowercase().ends_with(".glb") {
            continue;
        }
        let hulls = cache.entry(path).or_insert_with(|| {
            let bytes = sources.get(path).or_else(|| {
                sources
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(path))
                    .map(|(_, v)| v)
            });
            let hulls = match bytes {
                Some(bytes) => crate::prop_collision::collision_hulls_from_glb(bytes)
                    .unwrap_or_else(|err| {
                        tracing::warn!(model = path, %err, "cannot read proxy prop collision");
                        Vec::new()
                    }),
                None => Vec::new(),
            };
            if !hulls.is_empty() {
                result.models_with_collision += 1;
            }
            hulls
        });
        if hulls.is_empty() {
            continue;
        }
        let (brushes, skipped) = crate::prop_collision::instance_brushes(hulls, inst);
        result.skipped_pieces += skipped;
        let room = max_brushes.saturating_sub(result.brushes.len());
        if brushes.len() > room {
            result.skipped_pieces += brushes.len() - room;
            tracing::warn!(
                model = path,
                max_brushes,
                "proxy prop collision brush budget exhausted; remaining pieces skipped"
            );
        }
        if room > 0 && !brushes.is_empty() {
            result.instances_with_collision += 1;
        }
        result.brushes.extend(brushes.into_iter().take(room));
    }
    result
}

/// Package a [`CompiledWorld`] into a deterministic `.pk3` archive (`maps/<name>.egw`, its
/// `maps/<name>.egwbin` sidecar, `EHF1` heightfields, and any bundled original assets such as
/// vehicle `.glb` models).
pub fn write_compiled_world_pk3(
    world: &CompiledWorld,
    out_pk3: &Path,
) -> Result<BuildReport, ModkitError> {
    let mut files = BTreeMap::new();
    for (path, bytes) in world.manifest_files().map_err(ModkitError::Content)? {
        files.insert(path, EntrySource::Bytes(bytes));
    }
    for (path, bytes) in &world.heightfield_files {
        files.insert(path.clone(), EntrySource::Bytes(bytes.clone()));
    }
    for (path, bytes) in &world.extra_files {
        files.insert(path.clone(), EntrySource::Bytes(bytes.clone()));
    }
    if let Some(parent) = out_pk3.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| ModkitError::Io {
            path: parent.to_owned(),
            source,
        })?;
    }
    write_pk3(out_pk3, &files)?;
    Ok(BuildReport {
        pk3: out_pk3.to_owned(),
        entries: files.into_keys().collect(),
    })
}

/// Built-in procedurally generated ETGold Worlds that `etgold-modkit build` compiles from a
/// map directory without a `pack.toml` (e.g. `maps/tank_arena`).
pub const BUILTIN_WORLDS: &[&str] = &["tank_arena", "iron_valley"];

/// Compile the built-in world named by `pack_dir`'s last path component into
/// `<out_dir>/<name>.pk3`; `None` when `pack_dir` does not name a built-in world.
pub fn build_builtin_world(
    pack_dir: &Path,
    out_dir: &Path,
) -> Option<Result<BuildReport, ModkitError>> {
    let name = pack_dir.file_name()?.to_str()?;
    if !BUILTIN_WORLDS.contains(&name) {
        return None;
    }
    let compiled = match name {
        "tank_arena" => compile_tank_arena(),
        "iron_valley" => crate::showcase::compile_iron_valley_from(Some(pack_dir)),
        _ => return None,
    };
    Some(
        compiled.map_err(ModkitError::Content).and_then(|world| {
            write_compiled_world_pk3(&world, &out_dir.join(format!("{name}.pk3")))
        }),
    )
}

/// Procedurally generate the original **Tank Arena** ETGold World (`.egw`) test map geometry
/// (issue #52 / plan §7b.1):
///
/// - Open `32,768 × 32,768` id-unit (`±16,384`, ~1 km × 1 km) bowl with surrounding perimeter
///   hills, rolling central combat ridges (hull-down defilades), smooth drivable ramps, axial
///   vehicle lanes, opposing Axis (west) and Allies (east) motor pools, convex cover bunkers, and
///   spawn entities ready for Phase 4 on-foot validation and Phase 4b drivable vehicles (#58).
pub fn compile_tank_arena() -> Result<CompiledWorld, String> {
    const RES: u32 = 129;
    const HALF: f32 = 16_384.0;
    const TILE_SIZE: f32 = HALF * 2.0;
    const MIN_Z: f32 = -128.0;
    const MAX_Z: f32 = 1024.0;

    let mut samples = Vec::with_capacity((RES * RES) as usize);
    for iy in 0..RES {
        let v = iy as f32 / (RES - 1) as f32;
        let wy = -HALF + v * TILE_SIZE;
        for ix in 0..RES {
            let u = ix as f32 / (RES - 1) as f32;
            let wx = -HALF + u * TILE_SIZE;
            let z = tank_arena_height(wx, wy).clamp(MIN_Z, MAX_Z);
            let norm = ((z - MIN_Z) / (MAX_Z - MIN_Z)).clamp(0.0, 1.0);
            samples.push((norm * f32::from(u16::MAX)).round() as u16);
        }
    }

    let tile = HeightfieldTileInput {
        origin_xy: [-HALF, -HALF],
        tile_size: TILE_SIZE,
        min_z: MIN_Z,
        max_z: MAX_Z,
        resolution: RES,
        samples,
        surface_flags: SURF_GRAVEL | SURF_GRASS,
        splat_path: None,
        material_layers: vec![
            "terrain/tank_arena_dirt".to_owned(),
            "terrain/tank_arena_grass".to_owned(),
            "terrain/tank_arena_rock".to_owned(),
        ],
    };

    // Original convex cover structures, motor-pool concrete pads, and spawn/vehicle entities.
    let map_source = build_tank_arena_trenchbroom_map();

    let input = WorldCompileInput {
        name: "tank_arena".to_owned(),
        trenchbroom_map: Some(map_source),
        heightfields: vec![tile],
        instances: Vec::new(),
        sun: EgwSunLight {
            direction: [-0.45, -0.35, -0.82],
            color: [1.0, 0.96, 0.88],
            intensity: 3.2,
            ambient: [0.22, 0.26, 0.32],
        },
        command_map: Some(EgwCommandMap {
            image_path: "levelshots/tank_arena_cc.tga".to_owned(),
            world_mins_xy: [-HALF, -HALF],
            world_maxs_xy: [HALF, HALF],
        }),
        materials: vec![
            EgwMaterialRef {
                name: "terrain/tank_arena_dirt".to_owned(),
                ktx2_path: Some("textures/tank_arena/dirt.ktx2".to_owned()),
                fallback_path: "textures/tank_arena/dirt.tga".to_owned(),
                normal_ktx2_path: Some("textures/tank_arena/dirt_n.ktx2".to_owned()),
                normal_fallback_path: Some("textures/tank_arena/dirt_n.tga".to_owned()),
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: 0,
                uv_world_size: None,
            },
            EgwMaterialRef {
                name: "terrain/tank_arena_grass".to_owned(),
                ktx2_path: Some("textures/tank_arena/grass.ktx2".to_owned()),
                fallback_path: "textures/tank_arena/grass.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: 0,
                uv_world_size: None,
            },
        ],
        grass_mask_path: None,
        grass_layers: Vec::new(),
        generate_preview_glb: true,
        model_sources: BTreeMap::new(),
        model_search_dirs: Vec::new(),
    };

    let mut compiled = compile_world(&input)?;
    compiled.extra_files.push((
        "scripts/tank_arena.arena".to_owned(),
        TANK_ARENA_ARENA_SCRIPT.as_bytes().to_vec(),
    ));
    for bundle in build_all_vehicle_glbs()? {
        compiled
            .extra_files
            .push((bundle.lod0_path, bundle.lod0_bytes));
        compiled
            .extra_files
            .push((bundle.lod1_path, bundle.lod1_bytes));
    }
    Ok(compiled)
}

/// W:ET / ET:Legacy `.arena` metadata bundled in `tank_arena.pk3` so `etgold-ded` map voting
/// (`GT_WOLF_MAPVOTE` and `callvote map tank_arena`) and the client debriefing UI show the map's
/// display name and briefing.
const TANK_ARENA_ARENA_SCRIPT: &str = "{\n\
    map             \"tank_arena\"\n\
    longname        \"Tank Arena\"\n\
    type            \"wolfmp wolfsw wolflms\"\n\
    timelimit       20\n\
    axisRespawnTime     15\n\
    alliedRespawnTime   15\n\
    briefing        \"ETGold large-scale armored proving ground with opposing Axis and Allies motor pools, hull-down ridges, and drivable tanks and transport trucks.\"\n\
    axiswintext     \"Axis armor controls the arena.\"\n\
    alliedwintext   \"Allied armor controls the arena.\"\n\
    mapposition_x   500\n\
    mapposition_y   500\n\
}\n";

/// Deterministic Z-up elevation function for the original **Tank Arena** bowl.
#[must_use]
pub fn tank_arena_height(x: f32, y: f32) -> f32 {
    const HALF: f32 = 16_384.0;
    let nx = x / HALF; // -1..1
    let ny = y / HALF; // -1..1
    let radial = (nx * nx + ny * ny).sqrt();

    // Bowl rim rises smoothly near the arena perimeter (`r > 0.72`).
    let rim = if radial > 0.72 {
        let t = ((radial - 0.72) / 0.28).clamp(0.0, 1.0);
        t * t * 760.0
    } else {
        0.0
    };

    // Two hull-down north/south combat ridges with gentle drivable slopes (~8-12 degrees) and an
    // open central east-west vehicle highway around `y = 0`.
    let highway_flatten = (y.abs() / 1600.0).clamp(0.0, 1.0);
    let ridges = 96.0
        * (nx * std::f32::consts::TAU).cos()
        * (ny * std::f32::consts::PI).sin().abs()
        * highway_flatten;

    // Gentle central ramp mound at `(0, 0)` for on-foot & vehicle elevation testing.
    let center_r = (x * x + y * y).sqrt();
    let center_ramp = if center_r < 2400.0 {
        let t = 1.0 - (center_r / 2400.0);
        t * 144.0
    } else {
        0.0
    };

    let raw_height = (rim + ridges + center_ramp).clamp(-64.0, 960.0);

    // Smoothly flatten opposing Axis (west) and Allies (east) motor pools to z = 0 with a
    // 1024-unit graded apron so vehicles never encounter cliff steps leaving the staging pads.
    let pool_blend = |px: f32| -> f32 {
        let dx = (px.abs() - 1_400.0).max(0.0);
        let dy = (y.abs() - 1_800.0).max(0.0);
        let dist = (dx * dx + dy * dy).sqrt();
        let t = (dist / 1_024.0).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let motor_pool_mask = pool_blend(x + 9_900.0).min(pool_blend(x - 9_900.0));
    raw_height * motor_pool_mask
}

fn build_tank_arena_trenchbroom_map() -> String {
    let mut out = String::new();
    out.push_str("// Original ETGold Tank Arena test map geometry (issue #52)\n{\n");
    out.push_str("\"classname\" \"worldspawn\"\n");
    out.push_str("\"message\" \"Tank Arena\"\n");
    // Four symmetrical concrete cover walls around the central arena & motor pools.
    for (cx, cy, hx, hy, z0, z1) in [
        (-2800.0, 1200.0, 256.0, 64.0, -32.0, 128.0),
        (2800.0, -1200.0, 256.0, 64.0, -32.0, 128.0),
        (-9600.0, 1800.0, 512.0, 64.0, -32.0, 160.0),
        (9600.0, -1800.0, 512.0, 64.0, -32.0, 160.0),
    ] {
        push_axis_box_brush(
            &mut out,
            [cx - hx, cy - hy, z0],
            [cx + hx, cy + hy, z1],
            "textures/common/col_concrete",
        );
    }
    out.push_str("}\n");

    // Opposing motor-pool player spawns + deathmatch spawns + Phase 4b vehicle spawn markers.
    for (classname, x, y, z, angle) in [
        ("team_CTF_redspawn", -10_000, -400, 32, 0),
        ("team_CTF_redspawn", -10_000, 400, 32, 0),
        ("team_CTF_bluespawn", 10_000, -400, 32, 180),
        ("team_CTF_bluespawn", 10_000, 400, 32, 180),
        ("info_player_deathmatch", -9_600, 0, 32, 0),
        ("info_player_deathmatch", 9_600, 0, 32, 180),
        ("info_player_intermission", 0, -4_800, 640, 90),
    ] {
        out.push_str(&format!(
            "{{\n\"classname\" \"{classname}\"\n\"origin\" \"{x} {y} {z}\"\n\
             \"angle\" \"{angle}\"\n}}\n"
        ));
    }

    for (vtype, team, x, y, z, angle) in [
        ("tank", "axis", -9_200, -800, 4, 0),
        ("transport_truck", "axis", -9_200, 800, 4, 0),
        ("tank", "allies", 9_200, -800, 4, 180),
        ("transport_truck", "allies", 9_200, 800, 4, 180),
    ] {
        out.push_str(&format!(
            "{{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"{vtype}\"\n\
             \"team\" \"{team}\"\n\"origin\" \"{x} {y} {z}\"\n\"angle\" \"{angle}\"\n}}\n"
        ));
    }

    out
}

fn push_axis_box_brush(out: &mut String, mins: [f32; 3], maxs: [f32; 3], shader: &str) {
    let [x0, y0, z0] = mins;
    let [x1, y1, z1] = maxs;
    out.push_str("{\n");
    // Outward normal convention `(p2 - p0).cross(p1 - p0)`:
    // +X (x = x1)
    out.push_str(&format!(
        "( {x1} {y0} {z0} ) ( {x1} {y0} {z1} ) ( {x1} {y1} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    // -X (x = x0)
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x0} {y1} {z0} ) ( {x0} {y0} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    // +Y (y = y1)
    out.push_str(&format!(
        "( {x0} {y1} {z0} ) ( {x1} {y1} {z0} ) ( {x0} {y1} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    // -Y (y = y0)
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x0} {y0} {z1} ) ( {x1} {y0} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    // +Z (z = z1)
    out.push_str(&format!(
        "( {x0} {y0} {z1} ) ( {x0} {y1} {z1} ) ( {x1} {y0} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    // -Z (z = z0)
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x1} {y0} {z0} ) ( {x0} {y1} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    out.push_str("}\n");
}

/// Whether a brush face shader names a liquid / water volume (`CONTENTS_WATER`).
fn is_water_shader(shader: &str) -> bool {
    let lower = shader.trim().to_ascii_lowercase();
    lower.starts_with("textures/liquids/")
        || lower.starts_with("textures/liquids_sd/")
        || lower.starts_with("liquids/")
        || lower.starts_with("liquids_sd/")
        || lower == "common/water"
        || lower == "textures/common/water"
}

fn is_nodraw_brush_shader(shader: &str) -> bool {
    let lower = shader.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "noshader" || lower.starts_with("col_") {
        return true;
    }
    if lower.starts_with("common/") || lower.starts_with("textures/common/") {
        return !is_water_shader(&lower);
    }
    [
        "caulk", "nodraw", "clip", "trigger", "hint", "skip", "origin",
    ]
    .iter()
    .any(|k| {
        lower
            .rsplit('/')
            .next()
            .is_some_and(|leaf| leaf.contains(k))
    })
}

fn map_brush_to_egw(brush: &MapBrush) -> EgwCollisionBrush {
    let mut planes: Vec<EgwBrushPlane> = brush
        .planes
        .iter()
        .map(|p| EgwBrushPlane {
            normal: p.normal.to_array(),
            dist: p.dist,
            surface_flags: if is_nodraw_brush_shader(&p.shader) {
                SURF_NODRAW
            } else {
                0
            },
        })
        .collect();
    let all_nodraw = !brush.planes.is_empty()
        && brush
            .planes
            .iter()
            .all(|p| is_nodraw_brush_shader(&p.shader));
    let contents = if brush.planes.iter().any(|p| is_water_shader(&p.shader)) {
        CONTENTS_WATER
    } else {
        CONTENTS_SOLID
    };
    // Axial bevels (q3map `AddBrushBevels`): tangent planes at the exact vertex bounds so box
    // traces do not snag beyond the corners of rotated / sloped brushes.
    if brush.mins.is_finite() && brush.maxs.is_finite() {
        for (axis, dist) in [
            (Vec3::X, brush.maxs.x),
            (Vec3::NEG_X, -brush.mins.x),
            (Vec3::Y, brush.maxs.y),
            (Vec3::NEG_Y, -brush.mins.y),
            (Vec3::Z, brush.maxs.z),
            (Vec3::NEG_Z, -brush.mins.z),
        ] {
            let present = brush.planes.iter().any(|p| p.normal.dot(axis) >= 0.99999);
            if !present && planes.len() < MAX_EGW_PLANES_PER_BRUSH {
                planes.push(EgwBrushPlane {
                    normal: axis.to_array(),
                    dist,
                    surface_flags: if all_nodraw { SURF_NODRAW } else { 0 },
                });
            }
        }
    }
    EgwCollisionBrush {
        mins: brush.mins.to_array(),
        maxs: brush.maxs.to_array(),
        contents,
        planes,
    }
}

fn format_entity_block(ent: &MapEntity, inline_model_idx: Option<usize>) -> String {
    let mut s = String::from("{\n");
    for (k, v) in &ent.properties {
        s.push_str(&format!("\"{k}\" \"{v}\"\n"));
    }
    if let Some(idx) = inline_model_idx {
        s.push_str(&format!("\"model\" \"*{idx}\"\n"));
    }
    s.push('}');
    s
}

fn compute_entity_brush_bounds(brushes: &[MapBrush]) -> Option<(Vec3, Vec3)> {
    if brushes.is_empty() {
        return None;
    }
    let mut mins = Vec3::splat(f32::INFINITY);
    let mut maxs = Vec3::splat(f32::NEG_INFINITY);
    for brush in brushes {
        mins = mins.min(brush.mins);
        maxs = maxs.max(brush.maxs);
    }
    if mins.is_finite() && maxs.is_finite() {
        Some((mins, maxs))
    } else {
        None
    }
}

fn parse_vec3_prop(raw: &str) -> Option<Vec3> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    let z = parts.next()?.parse::<f32>().ok()?;
    if parts.next().is_some() || !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some(Vec3::new(x, y, z))
}

fn parse_rgb_color_prop(raw: &str, key: &str) -> Result<[f32; 3], String> {
    let v = parse_vec3_prop(raw)
        .ok_or_else(|| format!("worldspawn.{key}: invalid RGB vector '{raw}'"))?;
    if v.x < 0.0 || v.y < 0.0 || v.z < 0.0 {
        return Err(format!(
            "worldspawn.{key}: RGB components must be non-negative, got '{raw}'"
        ));
    }
    if v.x > 1.0 || v.y > 1.0 || v.z > 1.0 {
        if v.x > 255.0 || v.y > 255.0 || v.z > 255.0 {
            return Err(format!(
                "worldspawn.{key}: color255 components must be in 0..=255, got '{raw}'"
            ));
        }
        Ok([v.x / 255.0, v.y / 255.0, v.z / 255.0])
    } else {
        Ok(v.to_array())
    }
}

fn parse_worldspawn_metadata(ent: &MapEntity) -> Result<WorldspawnMetadata, String> {
    let get = |key: &str| {
        ent.properties
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    };
    let message = get("message").map(str::to_owned);
    let sun_direction = match get("sun_direction") {
        Some(raw) => {
            let v = parse_vec3_prop(raw)
                .ok_or_else(|| format!("worldspawn.sun_direction: invalid vector '{raw}'"))?;
            if v.length_squared() <= 1e-12 {
                return Err("worldspawn.sun_direction must be non-zero".to_owned());
            }
            Some(v.to_array())
        }
        None => None,
    };
    let sun_color = match get("sun_color") {
        Some(raw) => Some(parse_rgb_color_prop(raw, "sun_color")?),
        None => None,
    };
    let sun_intensity = match get("sun_intensity") {
        Some(raw) => {
            let v = raw
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| {
                    format!("worldspawn.sun_intensity: expected non-negative number, got '{raw}'")
                })?;
            Some(v)
        }
        None => None,
    };
    let ambient_color = match get("ambient_color") {
        Some(raw) => Some(parse_rgb_color_prop(raw, "ambient_color")?),
        None => None,
    };
    let egw_command_map = match get("egw_command_map") {
        Some(raw) if raw.eq_ignore_ascii_case("auto") => Some("auto".to_owned()),
        Some(raw) => {
            crate::manifest::check_pk3_path(raw)
                .map_err(|m| format!("worldspawn.egw_command_map: {m}"))?;
            Some(raw.to_owned())
        }
        None => None,
    };
    Ok(WorldspawnMetadata {
        message,
        sun_direction,
        sun_color,
        sun_intensity,
        ambient_color,
        egw_command_map,
    })
}

fn parse_hlod_cluster(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(n) = trimmed.parse::<u32>() {
        return Some(n);
    }
    // Deterministic FNV-1a 32-bit hash for named HLOD clusters from TrenchBroom FGD.
    let mut hash: u32 = 0x811c_9dc5;
    for byte in trimmed.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    Some(hash)
}

fn parse_bool_prop(raw: &str, context: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "false" | "no" => Ok(false),
        "1" | "true" | "yes" => Ok(true),
        other => Err(format!(
            "{context}: invalid boolean '{other}' (expected 0/1 or false/true)"
        )),
    }
}

fn parse_misc_gltf_prop_entity(ent: &MapEntity) -> Result<EgwInstance, String> {
    let get = |key: &str| {
        ent.properties
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    };
    let model_path = get("model")
        .ok_or_else(|| "misc_gltf_prop missing required 'model' property".to_owned())?;
    crate::manifest::check_pk3_path(model_path)
        .map_err(|m| format!("misc_gltf_prop.model: {m}"))?;

    let origin_raw = get("origin")
        .ok_or_else(|| format!("misc_gltf_prop '{model_path}' missing required 'origin'"))?;
    let origin = parse_vec3_prop(origin_raw)
        .ok_or_else(|| format!("misc_gltf_prop '{model_path}': invalid origin '{origin_raw}'"))?;
    if origin
        .to_array()
        .iter()
        .any(|c| !(-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(c))
    {
        return Err(format!(
            "misc_gltf_prop '{model_path}': origin {origin:?} exceeds ±{EGW_HARD_COORD_BOUND}"
        ));
    }

    let angles_deg = if let Some(raw) = get("angles") {
        parse_vec3_prop(raw)
            .ok_or_else(|| format!("misc_gltf_prop '{model_path}': invalid angles '{raw}'"))?
            .to_array()
    } else if let Some(raw) = get("angle") {
        let yaw = raw
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("misc_gltf_prop '{model_path}': invalid angle '{raw}'"))?;
        [0.0, yaw, 0.0]
    } else {
        [0.0, 0.0, 0.0]
    };

    let scale = match get("scale") {
        Some(raw) => raw
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or_else(|| {
                format!("misc_gltf_prop '{model_path}': scale must be positive, got '{raw}'")
            })?,
        None => 1.0,
    };

    let mut lod_models = Vec::new();
    if let Some(lod1) = get("lod1_model") {
        crate::manifest::check_pk3_path(lod1)
            .map_err(|m| format!("misc_gltf_prop '{model_path}'.lod1_model: {m}"))?;
        let dist = match get("lod1_dist") {
            Some(raw) => raw
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .ok_or_else(|| {
                    format!(
                        "misc_gltf_prop '{model_path}': lod1_dist must be positive, got '{raw}'"
                    )
                })?,
            None => DEFAULT_MISC_GLTF_LOD1_DIST,
        };
        lod_models.push(EgwLodEntry {
            max_distance: dist,
            model_path: lod1.to_owned(),
        });
    }

    let hlod_cluster = get("hlod_cluster").and_then(parse_hlod_cluster);
    let gameplay_occluder = match get("gameplay_occluder") {
        Some(raw) => parse_bool_prop(raw, &format!("misc_gltf_prop '{model_path}'"))?,
        None => false,
    };

    Ok(EgwInstance {
        model_path: model_path.to_owned(),
        origin: origin.to_array(),
        angles_deg,
        scale,
        hlod_cluster,
        gameplay_occluder,
        portal_area: -1,
        lod_models,
    })
}

fn normalize_hq_team(raw: &str, context: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("axis") {
        Ok("axis".to_owned())
    } else if trimmed.eq_ignore_ascii_case("allies") {
        Ok("allies".to_owned())
    } else {
        Err(format!(
            "{context}: invalid team '{trimmed}' (expected 'axis' or 'allies')"
        ))
    }
}

fn validate_region_id(raw: &str, context: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{context}: region_id must not be empty"));
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, ',' | '|' | ';' | '"' | '\\' | '\r' | '\n') || c.is_control())
    {
        return Err(format!(
            "{context}: region_id '{trimmed}' contains invalid control or delimiter characters"
        ));
    }
    Ok(trimmed.to_owned())
}

fn parse_territory_region_entity(ent: &MapEntity) -> Result<EgwTerritoryRegion, String> {
    let raw_id = ent
        .properties
        .get("region_id")
        .or_else(|| ent.properties.get("targetname"))
        .map(String::as_str)
        .unwrap_or("");
    let id = validate_region_id(raw_id, "territory_region")?;

    let name = ent
        .properties
        .get("region_name")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&id)
        .to_owned();

    let is_hq_team = match ent
        .properties
        .get("is_hq_team")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(normalize_hq_team(
            raw,
            &format!("territory_region '{id}'.is_hq_team"),
        )?),
        None => None,
    };

    let (mins, maxs) = if let Some(bounds) = compute_entity_brush_bounds(&ent.brushes) {
        bounds
    } else if let (Some(mins_raw), Some(maxs_raw)) =
        (ent.properties.get("mins"), ent.properties.get("maxs"))
    {
        let mins = parse_vec3_prop(mins_raw)
            .ok_or_else(|| format!("territory_region '{id}': invalid mins '{mins_raw}'"))?;
        let maxs = parse_vec3_prop(maxs_raw)
            .ok_or_else(|| format!("territory_region '{id}': invalid maxs '{maxs_raw}'"))?;
        (mins, maxs)
    } else {
        return Err(format!(
            "territory_region '{id}' must contain at least one brush volume"
        ));
    };

    Ok(EgwTerritoryRegion {
        id,
        name,
        mins: mins.to_array(),
        maxs: maxs.to_array(),
        is_hq_team,
    })
}

fn parse_territory_link_entity(ent: &MapEntity) -> Result<(String, String), String> {
    let from = validate_region_id(
        ent.properties
            .get("from_region")
            .map(String::as_str)
            .unwrap_or(""),
        "territory_link.from_region",
    )?;
    let to = validate_region_id(
        ent.properties
            .get("to_region")
            .map(String::as_str)
            .unwrap_or(""),
        "territory_link.to_region",
    )?;
    if from == to {
        return Err(format!(
            "territory_link cannot connect region '{from}' to itself"
        ));
    }
    Ok((from, to))
}

fn parse_territory_capture_point_entity(
    ent: &MapEntity,
) -> Result<(String, Option<(Vec3, Vec3)>), String> {
    let region_id = validate_region_id(
        ent.properties
            .get("region_id")
            .map(String::as_str)
            .unwrap_or(""),
        "territory_capture_point",
    )?;
    let bounds = compute_entity_brush_bounds(&ent.brushes);
    let has_origin = ent
        .properties
        .get("origin")
        .map(String::as_str)
        .and_then(parse_vec3_prop)
        .is_some();
    if bounds.is_none() && !has_origin {
        return Err(format!(
            "territory_capture_point in region '{region_id}' must define brush geometry \
             or a valid origin"
        ));
    }
    Ok((region_id, bounds))
}

fn parse_team_hq_entity(ent: &MapEntity) -> Result<(String, String), String> {
    let team = normalize_hq_team(
        ent.properties.get("team").map(String::as_str).unwrap_or(""),
        "team_hq.team",
    )?;
    let region_id = validate_region_id(
        ent.properties
            .get("region_id")
            .map(String::as_str)
            .unwrap_or(""),
        "team_hq",
    )?;
    Ok((team, region_id))
}

fn format_volume_marker_entity_block(ent: &MapEntity, bounds: Option<(Vec3, Vec3)>) -> String {
    let mut props = ent.properties.clone();
    if let Some((mins, maxs)) = bounds {
        props
            .entry("mins".to_owned())
            .or_insert_with(|| format!("{} {} {}", mins.x, mins.y, mins.z));
        props
            .entry("maxs".to_owned())
            .or_insert_with(|| format!("{} {} {}", maxs.x, maxs.y, maxs.z));
    }
    let mut s = String::from("{\n");
    for (k, v) in &props {
        s.push_str(&format!("\"{k}\" \"{v}\"\n"));
    }
    s.push('}');
    s
}

fn format_capture_point_entity_block(ent: &MapEntity, bounds: Option<(Vec3, Vec3)>) -> String {
    let mut props = ent.properties.clone();
    if let Some((mins, maxs)) = bounds {
        let center = (mins + maxs) * 0.5;
        props
            .entry("mins".to_owned())
            .or_insert_with(|| format!("{} {} {}", mins.x, mins.y, mins.z));
        props
            .entry("maxs".to_owned())
            .or_insert_with(|| format!("{} {} {}", maxs.x, maxs.y, maxs.z));
        props
            .entry("origin".to_owned())
            .or_insert_with(|| format!("{} {} {}", center.x, center.y, center.z));
    }
    props
        .entry("point_name".to_owned())
        .or_insert_with(|| "A".to_owned());
    let mut s = String::from("{\n");
    for (k, v) in &props {
        s.push_str(&format!("\"{k}\" \"{v}\"\n"));
    }
    s.push('}');
    s
}

fn finalize_territory_graph(
    territories: &mut [EgwTerritoryRegion],
    region_index_by_id: &BTreeMap<String, usize>,
    raw_links: &[(String, String)],
    raw_capture_points: &[String],
    raw_team_hqs: &[(String, String)],
) -> Result<Vec<(String, String)>, String> {
    if territories.len() > MAX_EGW_TERRITORIES {
        return Err(format!(
            "territory_region count {} exceeds MAX_EGW_TERRITORIES ({MAX_EGW_TERRITORIES})",
            territories.len()
        ));
    }

    for (team, region_id) in raw_team_hqs {
        let &idx = region_index_by_id.get(region_id).ok_or_else(|| {
            format!("team_hq for '{team}' references unknown territory_region '{region_id}'")
        })?;
        if let Some(existing) = territories[idx].is_hq_team.as_deref()
            && !existing.eq_ignore_ascii_case(team)
        {
            return Err(format!(
                "territory_region '{region_id}' has conflicting HQ teams '{existing}' and '{team}'"
            ));
        }
        territories[idx].is_hq_team = Some(team.clone());
    }

    for region_id in raw_capture_points {
        if !region_index_by_id.contains_key(region_id) {
            return Err(format!(
                "territory_capture_point references unknown territory_region '{region_id}'"
            ));
        }
    }

    let mut seen_edges: BTreeSet<(String, String)> = BTreeSet::new();
    let mut validated_links = Vec::with_capacity(raw_links.len());
    for (from, to) in raw_links {
        if !region_index_by_id.contains_key(from) {
            return Err(format!(
                "territory_link references unknown from_region '{from}'"
            ));
        }
        if !region_index_by_id.contains_key(to) {
            return Err(format!(
                "territory_link references unknown to_region '{to}'"
            ));
        }
        let canonical = if from <= to {
            (from.clone(), to.clone())
        } else {
            (to.clone(), from.clone())
        };
        if seen_edges.insert(canonical) {
            validated_links.push((from.clone(), to.clone()));
        }
    }

    if !territories.is_empty() {
        let has_axis_hq = territories
            .iter()
            .any(|r| r.is_hq_team.as_deref() == Some("axis"));
        let has_allies_hq = territories
            .iter()
            .any(|r| r.is_hq_team.as_deref() == Some("allies"));
        if !has_axis_hq || !has_allies_hq {
            return Err(format!(
                "territory map requires both an Axis HQ and an Allies HQ \
                 (axis_hq={has_axis_hq}, allies_hq={has_allies_hq})"
            ));
        }
    }

    Ok(validated_links)
}

#[cfg(test)]
mod tests {
    use etgold_models::{GlbLimits, GlbScene};
    use etgold_physics::{
        EgwCollisionWorld, EgwHeightfieldData, PmoveConfig, PmoveInput, PmovePlayerState,
        VehicleMoveInput, VehicleMoveState, VehicleType, VmoveConfig, pmove, vmove,
    };

    use super::*;

    #[test]
    fn builtin_world_dirs_compile_to_a_named_pk3_and_others_are_left_to_packs() {
        let out = std::env::temp_dir().join(format!(
            "etgold-modkit-builtin-world-{}",
            std::process::id()
        ));
        let report = build_builtin_world(Path::new("maps/tank_arena"), &out)
            .expect("tank_arena is built in")
            .expect("compiles");
        assert_eq!(report.pk3, out.join("tank_arena.pk3"));
        assert!(report.pk3.is_file());
        assert!(report.entries.iter().any(|e| e == "maps/tank_arena.egw"));
        assert!(
            report
                .entries
                .iter()
                .any(|e| e == "scripts/tank_arena.arena")
        );
        assert!(
            report
                .entries
                .iter()
                .any(|e| e == "models/vehicles/tank_lod0.glb")
        );
        assert!(build_builtin_world(Path::new("mods/xmas"), &out).is_none());
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn tank_arena_compiles_validates_and_matches_server_client_pmove_parity() {
        let compiled = compile_tank_arena().expect("compile Tank Arena");
        assert_eq!(compiled.manifest.name, "tank_arena");
        assert_eq!(compiled.manifest.tiles.len(), 1);
        assert_eq!(compiled.manifest.collision_brushes.len(), 4);
        assert!(!compiled.manifest.exceeds_recommended_bounds());

        // Preview GLB must be a valid glTF 2.0 binary with POSITION min/max.
        let preview = compiled.preview_glb.as_ref().expect("preview GLB");
        let glb_scene =
            GlbScene::from_bytes(preview, &GlbLimits::default()).expect("valid preview GLB");
        assert!(!glb_scene.primitives.is_empty());

        // Decode EHF1 tile and build two independent EgwCollisionWorld instances (server + client).
        let tile_meta = compiled.manifest.tiles[0].clone();
        let tile_data = EgwHeightfieldTileData::decode_ehf(&compiled.heightfield_files[0].1)
            .expect("decode EHF1");
        let server_world = EgwCollisionWorld::from_manifest(
            &compiled.manifest,
            vec![EgwHeightfieldData::new(
                tile_meta.clone(),
                tile_data.clone(),
            )],
        );
        let client_world = EgwCollisionWorld::from_manifest(
            &compiled.manifest,
            vec![EgwHeightfieldData::new(tile_meta, tile_data)],
        );

        // Simulate walking across the flat motor pool toward the central ramp on both worlds.
        let mut server_ps = PmovePlayerState {
            origin: Vec3::new(-9_600.0, 0.0, 48.0),
            command_time: 0,
            ..Default::default()
        };
        let mut client_ps = server_ps.clone();
        let cfg = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..Default::default()
        };

        for step in 1..=60 {
            let input = PmoveInput {
                server_time: step * 16,
                forward_move: 127,
                ..Default::default()
            };
            pmove(&mut server_ps, &input, &server_world, &cfg);
            pmove(&mut client_ps, &input, &client_world, &cfg);
        }

        // Server authority and client prediction must stay bit-identical on Tank Arena terrain.
        assert_eq!(server_ps.origin, client_ps.origin);
        assert_eq!(server_ps.velocity, client_ps.velocity);
        assert!(
            server_ps.origin.x > -9_500.0,
            "player should walk forward across Tank Arena motor pool, got {:?}",
            server_ps.origin
        );
        assert!(
            server_ps.origin.z > 10.0 && server_ps.origin.z < 64.0,
            "player should stand on Tank Arena ground, got z={}",
            server_ps.origin.z
        );
    }

    #[test]
    fn tank_arena_bundles_vehicle_glbs_and_matches_vmove_parity() {
        let compiled = compile_tank_arena().expect("compile Tank Arena");
        let arena_files: Vec<_> = compiled
            .extra_files
            .iter()
            .filter(|(path, _)| path == "scripts/tank_arena.arena")
            .collect();
        assert_eq!(arena_files.len(), 1);
        let arena_text = std::str::from_utf8(&arena_files[0].1).expect("utf8 arena script");
        assert!(arena_text.contains("\"tank_arena\""));

        let glb_files: Vec<_> = compiled
            .extra_files
            .iter()
            .filter(|(path, _)| path.ends_with(".glb"))
            .collect();
        assert_eq!(glb_files.len(), 4);
        assert_eq!(compiled.extra_files.len(), 5);
        for (path, bytes) in glb_files {
            let scene = GlbScene::from_bytes(bytes, &GlbLimits::runtime_prop())
                .unwrap_or_else(|e| panic!("invalid vehicle GLB {path}: {e}"));
            assert!(!scene.primitives.is_empty());
        }

        let tile_meta = compiled.manifest.tiles[0].clone();
        let tile_data = EgwHeightfieldTileData::decode_ehf(&compiled.heightfield_files[0].1)
            .expect("decode EHF1");
        let server_world = EgwCollisionWorld::from_manifest(
            &compiled.manifest,
            vec![EgwHeightfieldData::new(
                tile_meta.clone(),
                tile_data.clone(),
            )],
        );
        let client_world = EgwCollisionWorld::from_manifest(
            &compiled.manifest,
            vec![EgwHeightfieldData::new(tile_meta, tile_data)],
        );

        let mut server_tank =
            VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(-9_200.0, -800.0, 24.0), 0.0, 0);
        let mut client_tank = server_tank.clone();
        let vcfg = VmoveConfig::default();

        for step in 1..=80 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 127,
                right_move: if step > 40 { 32 } else { 0 },
                up_move: 0,
                driver_aim_angles: Vec3::new(-6.0, 15.0, 0.0),
                has_driver: true,
                top_gunner_aim_angles: Some(Vec3::new(-10.0, 30.0, 0.0)),
            };
            vmove(&mut server_tank, &input, &server_world, 512, &vcfg);
            vmove(&mut client_tank, &input, &client_world, 512, &vcfg);
        }

        assert_eq!(server_tank, client_tank);
        // 80 x 16 ms from rest: the tank accelerates to ~220 u/s and covers ~130 units.
        assert!(
            server_tank.origin.x > -9_100.0 && server_tank.velocity.x > 100.0,
            "tank should drive forward out of the motor pool, got {:?} / {:?}",
            server_tank.origin,
            server_tank.velocity
        );
    }

    fn build_territory_test_map(extra_entities: &str, include_allies_hq: bool) -> String {
        let mut out = String::new();
        out.push_str("{\n\"classname\" \"worldspawn\"\n\"message\" \"Territory Test\"\n}\n");

        // Axis HQ region (designated via is_hq_team property)
        out.push_str(
            "{\n\"classname\" \"territory_region\"\n\"region_id\" \"axis_hq\"\n\
             \"region_name\" \"Axis Depot\"\n\"is_hq_team\" \"axis\"\n",
        );
        push_axis_box_brush(
            &mut out,
            [-4096.0, -1024.0, -64.0],
            [-2048.0, 1024.0, 512.0],
            "textures/common/trigger",
        );
        out.push_str("}\n");

        // Midfield region with two capture points
        out.push_str(
            "{\n\"classname\" \"territory_region\"\n\"region_id\" \"bridge\"\n\
             \"region_name\" \"River Bridge\"\n",
        );
        push_axis_box_brush(
            &mut out,
            [-1024.0, -1024.0, -64.0],
            [1024.0, 1024.0, 512.0],
            "textures/common/trigger",
        );
        out.push_str("}\n");

        // Capture point A in midfield
        out.push_str(
            "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"bridge\"\n\
             \"point_name\" \"A\"\n",
        );
        push_axis_box_brush(
            &mut out,
            [-256.0, -256.0, 0.0],
            [256.0, 256.0, 192.0],
            "textures/common/trigger",
        );
        out.push_str("}\n");

        // Allies HQ region (designated via team_hq marker entity below)
        out.push_str(
            "{\n\"classname\" \"territory_region\"\n\"region_id\" \"allies_hq\"\n\
             \"region_name\" \"Allied Airfield\"\n",
        );
        push_axis_box_brush(
            &mut out,
            [2048.0, -1024.0, -64.0],
            [4096.0, 1024.0, 512.0],
            "textures/common/trigger",
        );
        out.push_str("}\n");

        if include_allies_hq {
            out.push_str(
                "{\n\"classname\" \"team_hq\"\n\"team\" \"allies\"\n\
                 \"region_id\" \"allies_hq\"\n\"origin\" \"3072 0 64\"\n}\n",
            );
        }

        // Links (including reverse duplicate that must be deduplicated cleanly)
        out.push_str(
            "{\n\"classname\" \"territory_link\"\n\"from_region\" \"axis_hq\"\n\
             \"to_region\" \"bridge\"\n}\n",
        );
        out.push_str(
            "{\n\"classname\" \"territory_link\"\n\"from_region\" \"bridge\"\n\
             \"to_region\" \"axis_hq\"\n}\n",
        );
        out.push_str(
            "{\n\"classname\" \"territory_link\"\n\"from_region\" \"bridge\"\n\
             \"to_region\" \"allies_hq\"\n}\n",
        );

        out.push_str(extra_entities);
        out
    }

    fn territory_compile_input(map_text: String) -> WorldCompileInput {
        WorldCompileInput {
            name: "territory_test".to_owned(),
            trenchbroom_map: Some(map_text),
            heightfields: Vec::new(),
            instances: Vec::new(),
            sun: EgwSunLight::default(),
            command_map: None,
            materials: Vec::new(),
            grass_mask_path: None,
            grass_layers: Vec::new(),
            generate_preview_glb: false,
            model_sources: BTreeMap::new(),
            model_search_dirs: Vec::new(),
        }
    }

    #[test]
    fn textured_world_brushes_emit_a_surface_companion() {
        let map = r#"
{
"classname" "worldspawn"
{
( -32 -32 0 ) ( -32 32 0 ) ( -32 -32 64 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( 32 -32 0 ) ( 32 -32 64 ) ( 32 32 0 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -32 -32 0 ) ( -32 -32 64 ) ( 32 -32 0 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -32 32 0 ) ( 32 32 0 ) ( -32 32 64 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -32 -32 0 ) ( 32 -32 0 ) ( -32 32 0 ) textures/common/caulk 0 0 0 1 1
( -32 -32 64 ) ( -32 32 64 ) ( 32 -32 64 ) textures/town_roof/roof_c02 0 0 0 0.5 0.5
}
{
( 100 -16 0 ) ( 100 16 0 ) ( 100 -16 32 ) textures/common/col_concrete 0 0 0 1 1
( 132 -16 0 ) ( 132 -16 32 ) ( 132 16 0 ) textures/common/col_concrete 0 0 0 1 1
( 100 -16 0 ) ( 100 -16 32 ) ( 132 -16 0 ) textures/common/col_concrete 0 0 0 1 1
( 100 16 0 ) ( 132 16 0 ) ( 100 16 32 ) textures/common/col_concrete 0 0 0 1 1
( 100 -16 0 ) ( 132 -16 0 ) ( 100 16 0 ) textures/common/col_concrete 0 0 0 1 1
( 100 -16 32 ) ( 100 16 32 ) ( 132 -16 32 ) textures/common/col_concrete 0 0 0 1 1
}
"sky" "textures/skies/sd_batterysky"
}
"#;
        let compiled = compile_world(&territory_compile_input(map.to_owned())).expect("compile");
        let (path, bytes) = compiled
            .extra_files
            .iter()
            .find(|(p, _)| p.ends_with(".egwsurf"))
            .expect("surface companion");
        assert_eq!(path, "maps/territory_test.egwsurf");
        let table =
            EgwSurfaceTable::parse(std::str::from_utf8(bytes).expect("utf8")).expect("parse");
        // Five drawn faces of brush 0 (caulk skipped); the tool-textured brush has none.
        assert_eq!(table.faces.len(), 5);
        assert!(table.faces.iter().all(|f| f.brush == 0 && f.plane != 4));
        assert_eq!(table.faces_for(&compiled.manifest).count(), 5);
        assert!(compiled.manifest.entity_string.contains("sd_batterysky"));
    }

    #[test]
    fn compiles_territory_entities_into_validated_egw_manifest() {
        let map_text = build_territory_test_map("", true);
        let compiled = compile_world(&territory_compile_input(map_text))
            .expect("valid territory map should compile");

        assert_eq!(compiled.manifest.territories.len(), 3);
        assert_eq!(compiled.manifest.territories[0].id, "axis_hq");
        assert_eq!(compiled.manifest.territories[0].name, "Axis Depot");
        assert_eq!(
            compiled.manifest.territories[0].is_hq_team.as_deref(),
            Some("axis")
        );
        assert_eq!(compiled.manifest.territories[1].id, "bridge");
        assert_eq!(compiled.manifest.territories[1].is_hq_team, None);
        assert_eq!(compiled.manifest.territories[2].id, "allies_hq");
        assert_eq!(
            compiled.manifest.territories[2].is_hq_team.as_deref(),
            Some("allies")
        );

        // Reverse duplicate (bridge -> axis_hq) is deduplicated to 2 unique undirected links.
        assert_eq!(
            compiled.manifest.territory_links,
            vec![
                ("axis_hq".to_owned(), "bridge".to_owned()),
                ("bridge".to_owned(), "allies_hq".to_owned()),
            ]
        );

        // Territory brush volumes must NOT become solid inline collision models.
        assert!(compiled.manifest.inline_models.is_empty());

        // Capture point brush volume is preserved in entity_string with computed center/bounds.
        assert!(
            compiled
                .manifest
                .entity_string
                .contains("\"classname\" \"territory_capture_point\"")
        );
        assert!(
            compiled
                .manifest
                .entity_string
                .contains("\"origin\" \"0 0 96\"")
        );
    }

    #[test]
    fn rejects_invalid_territory_links_missing_hq_and_unknown_refs() {
        // Unknown link endpoint
        let bad_link = build_territory_test_map(
            "{\n\"classname\" \"territory_link\"\n\"from_region\" \"bridge\"\n\
             \"to_region\" \"ghost_sector\"\n}\n",
            true,
        );
        let err = compile_world(&territory_compile_input(bad_link))
            .expect_err("unknown link target must fail");
        assert!(err.contains("ghost_sector"), "unexpected error: {err}");

        // Self-loop link
        let self_link = build_territory_test_map(
            "{\n\"classname\" \"territory_link\"\n\"from_region\" \"bridge\"\n\
             \"to_region\" \"bridge\"\n}\n",
            true,
        );
        let err = compile_world(&territory_compile_input(self_link))
            .expect_err("self-loop link must fail");
        assert!(err.contains("itself"), "unexpected error: {err}");

        // Missing Allies HQ
        let missing_hq = build_territory_test_map("", false);
        let err = compile_world(&territory_compile_input(missing_hq))
            .expect_err("missing Allies HQ must fail");
        assert!(err.contains("Allies HQ"), "unexpected error: {err}");

        // Conflicting team_hq on Axis HQ region
        let conflict_hq = build_territory_test_map(
            "{\n\"classname\" \"team_hq\"\n\"team\" \"allies\"\n\
             \"region_id\" \"axis_hq\"\n}\n",
            true,
        );
        let err = compile_world(&territory_compile_input(conflict_hq))
            .expect_err("conflicting HQ team must fail");
        assert!(
            err.contains("conflicting HQ teams"),
            "unexpected error: {err}"
        );

        // Capture point referencing nonexistent region
        let bad_cap = build_territory_test_map(
            "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"missing\"\n\
             \"point_name\" \"B\"\n\"origin\" \"0 0 32\"\n}\n",
            true,
        );
        let err = compile_world(&territory_compile_input(bad_cap))
            .expect_err("capture point for unknown region must fail");
        assert!(err.contains("missing"), "unexpected error: {err}");
    }

    fn col_prop_glb() -> Vec<u8> {
        use crate::glb::{GeoAccum, GlbBuilder, oriented_box_mesh};
        let mut b = GlbBuilder::new();
        let mat = b.add_material("crate", [0.5, 0.4, 0.3, 1.0], 0.0, 0.9);
        let mut geo = GeoAccum::default();
        geo.push_box(Vec3::new(-32.0, -32.0, 0.0), Vec3::new(32.0, 32.0, 64.0));
        let mesh = b.add_mesh("crate", &geo, mat).expect("mesh");
        let (v, t) = oriented_box_mesh(
            Vec3::new(0.0, 0.0, 32.0),
            [Vec3::X, Vec3::Y, Vec3::Z],
            Vec3::splat(32.0),
        );
        let col = b.add_collision_mesh("col_crate", &v, &t).expect("col");
        let n0 = b.add_node("crate", Some(mesh), Vec3::ZERO, Vec::new());
        let n1 = b.add_node("col_wood_crate", Some(col), Vec3::ZERO, Vec::new());
        b.finish(vec![n0, n1]).expect("glb")
    }

    #[test]
    fn instance_col_nodes_compile_into_solid_brushes_from_sources_and_search_dirs() {
        let instance = |path: &str, x: f32| EgwInstance {
            model_path: path.to_owned(),
            origin: [x, 0.0, 0.0],
            angles_deg: [0.0, 45.0, 0.0],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        };
        let dir = std::env::temp_dir().join(format!("etgold-modkit-col-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("models")).expect("mkdir");
        fs::write(dir.join("models/disk_crate.glb"), col_prop_glb()).expect("write glb");

        let mut input = territory_compile_input(String::new());
        input.trenchbroom_map = None;
        input.instances = vec![
            instance("models/mem_crate.glb", 0.0),
            instance("models/disk_crate.glb", 512.0),
            instance("models/missing.glb", 1024.0),
        ];
        input
            .model_sources
            .insert("models/mem_crate.glb".to_owned(), col_prop_glb());
        input.model_search_dirs = vec![dir.clone()];
        let compiled = compile_world(&input).expect("compile");
        let _ = fs::remove_dir_all(&dir);

        // One brush per available instance; the missing model contributes none.
        assert_eq!(compiled.manifest.collision_brushes.len(), 2);
        let world = EgwCollisionWorld::from_manifest(&compiled.manifest, Vec::new());
        use etgold_physics::CollisionWorld;
        for x in [0.0f32, 512.0] {
            assert_ne!(
                world.point_contents(Vec3::new(x, 0.0, 32.0), 0) & CONTENTS_SOLID,
                0
            );
            // A corner of the unrotated box lies outside the 45-degree yawed hull.
            assert_eq!(
                world.point_contents(Vec3::new(x + 30.0, 30.0, 32.0), 0) & CONTENTS_SOLID,
                0
            );
        }
        let brush = &compiled.manifest.collision_brushes[0];
        // 4 yawed sides + top/bottom + 4 axial bevels, all invisible wood.
        assert_eq!(brush.planes.len(), 10);
        assert!(brush.planes.iter().all(|p| p.surface_flags
            == etgold_physics::SURF_WOOD | etgold_physics::SURF_NODRAW));
    }

    #[test]
    fn stock_md3_col_proxy_compiles_into_solid_brush() {
        let mut input = territory_compile_input(String::new());
        input.trenchbroom_map = None;
        input.instances = vec![EgwInstance {
            model_path: "models/mapobjects/sandbags/sandbags.md3".to_owned(),
            origin: [128.0, 0.0, 0.0],
            angles_deg: [0.0, 0.0, 0.0],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        }];
        input.model_sources.insert(
            "models/mapobjects/sandbags/sandbags.md3".to_owned(),
            col_prop_glb(),
        );
        let compiled = compile_world(&input).expect("compile");
        assert_eq!(compiled.manifest.collision_brushes.len(), 1);
        let world = EgwCollisionWorld::from_manifest(&compiled.manifest, Vec::new());
        use etgold_physics::CollisionWorld;
        assert_ne!(
            world.point_contents(Vec3::new(128.0, 0.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );
    }

    #[test]
    fn misc_gltf_prop_and_worldspawn_metadata_compile_into_egw() {
        let map = r#"
{
"classname" "worldspawn"
"message" "Bridgehead"
"sun_direction" "-0.5 -0.25 -0.82"
"sun_color" "255 204 153"
"sun_intensity" "2.75"
"ambient_color" "51 76.5 102"
"egw_command_map" "levelshots/bridgehead_cc.tga"
}
{
"classname" "misc_gltf_prop"
"model" "models/crate.glb"
"origin" "320 64 0"
"angles" "0 90 0"
"scale" "1.5"
"lod1_model" "models/crate_lod1.glb"
"lod1_dist" "3000"
"hlod_cluster" "7"
"gameplay_occluder" "1"
}
{
"classname" "misc_gltf_prop"
"model" "models/crate.glb"
"origin" "-320 0 0"
"angle" "45"
"hlod_cluster" "village_east"
}
{
"classname" "info_player_deathmatch"
"origin" "0 0 32"
}
"#;
        let mut input = territory_compile_input(map.to_owned());
        input
            .model_sources
            .insert("models/crate.glb".to_owned(), col_prop_glb());

        let compiled = compile_world(&input).expect("compile");
        let egw = &compiled.manifest;

        // misc_gltf_prop extracted into instances and stripped from entity_string.
        assert_eq!(egw.instances.len(), 2);
        assert!(!egw.entity_string.contains("misc_gltf_prop"));
        assert!(egw.entity_string.contains("info_player_deathmatch"));

        assert_eq!(egw.instances[0].model_path, "models/crate.glb");
        assert_eq!(egw.instances[0].origin, [320.0, 64.0, 0.0]);
        assert_eq!(egw.instances[0].angles_deg, [0.0, 90.0, 0.0]);
        assert_eq!(egw.instances[0].scale, 1.5);
        assert_eq!(egw.instances[0].hlod_cluster, Some(7));
        assert!(egw.instances[0].gameplay_occluder);
        assert_eq!(egw.instances[0].lod_models.len(), 1);
        assert_eq!(egw.instances[0].lod_models[0].max_distance, 3000.0);

        assert_eq!(egw.instances[1].angles_deg, [0.0, 45.0, 0.0]);
        assert!(egw.instances[1].hlod_cluster.is_some());

        // col_* collision compiled for both .map-placed props.
        assert_eq!(egw.collision_brushes.len(), 2);
        let world = EgwCollisionWorld::from_manifest(egw, Vec::new());
        use etgold_physics::CollisionWorld;
        assert_ne!(
            world.point_contents(Vec3::new(320.0, 64.0, 48.0), 0) & CONTENTS_SOLID,
            0
        );

        // worldspawn lighting & command map defaults applied (color255 normalized to 0..1).
        assert_eq!(egw.sun.direction, [-0.5, -0.25, -0.82]);
        assert!((egw.sun.color[0] - 1.0).abs() < 1e-4);
        assert!((egw.sun.color[1] - 0.8).abs() < 1e-4);
        assert!((egw.sun.color[2] - 0.6).abs() < 1e-4);
        assert_eq!(egw.sun.intensity, 2.75);
        assert!((egw.sun.ambient[0] - 0.2).abs() < 1e-4);
        assert!((egw.sun.ambient[1] - 0.3).abs() < 1e-4);
        assert!((egw.sun.ambient[2] - 0.4).abs() < 1e-4);

        let cm = egw.command_map.as_ref().expect("worldspawn command map");
        assert_eq!(cm.image_path, "levelshots/bridgehead_cc.tga");
    }
}
