use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use etgold_bsp::egw::EgwInlineBrushFace;
use etgold_bsp::{
    EGW_FORMAT_VERSION, EGW_SURFACE_FORMAT_VERSION, EgwBrushFace, EgwBrushPlane, EgwCollisionBrush,
    EgwCommandMap, EgwGrassLayer, EgwHeightfieldTile, EgwHeightfieldTileData, EgwInlineModel,
    EgwInstance, EgwManifest, EgwMaterialRef, EgwProbeVolume, EgwSunLight, EgwSurfaceTable,
    EgwTerritoryRegion, MAX_EGW_BRUSHES, MAX_EGW_INSTANCES, MAX_EGW_MATERIAL_LAYERS_PER_TILE,
    MAX_EGW_PLANES_PER_BRUSH, parse_vec3,
};
use etgold_physics::{
    CONTENTS_PLAYERCLIP, CONTENTS_SOLID, CONTENTS_WATER, SURF_LADDER, SURF_NODRAW, SURF_SLICK,
};
use glam::Vec3;

use super::entities::{
    WorldspawnMetadata, compute_entity_brush_bounds, finalize_territory_graph,
    format_capture_point_entity_block, format_entity_block, format_inline_entity_block,
    format_volume_marker_entity_block, is_volume_marker_entity, parse_misc_gltf_prop_entity,
    parse_team_hq_entity, parse_territory_capture_point_entity, parse_territory_link_entity,
    parse_territory_region_entity, parse_worldspawn_metadata,
};
use crate::trenchbroom::{
    DEFAULT_PREVIEW_RESOLUTION, MapBrush, TerrainPreviewTile, build_multi_tile_terrain_preview_glb,
    parse_trenchbroom_map,
};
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

impl HeightfieldTileInput {
    /// Locate the first tile covering `(wx, wy)` and return `(tile_index, tile, u, v)`.
    pub(crate) fn find_in(tiles: &[Self], wx: f32, wy: f32) -> Option<(usize, &Self, f32, f32)> {
        for (idx, tile) in tiles.iter().enumerate() {
            let max_x = tile.origin_xy[0] + tile.tile_size;
            let max_y = tile.origin_xy[1] + tile.tile_size;
            if (tile.origin_xy[0]..=max_x).contains(&wx)
                && (tile.origin_xy[1]..=max_y).contains(&wy)
            {
                let u = ((wx - tile.origin_xy[0]) / tile.tile_size).clamp(0.0, 1.0);
                let v = ((wy - tile.origin_xy[1]) / tile.tile_size).clamp(0.0, 1.0);
                return Some((idx, tile, u, v));
            }
        }
        None
    }

    pub(crate) fn grid_height(&self, x: usize, y: usize) -> f32 {
        let res = self.resolution as usize;
        if res == 0 || self.samples.is_empty() {
            return self.min_z;
        }
        let cx = x.min(res - 1);
        let cy = y.min(res - 1);
        let Some(&raw) = self.samples.get(cy * res + cx) else {
            return self.min_z;
        };
        self.min_z + (f32::from(raw) / f32::from(u16::MAX)) * (self.max_z - self.min_z)
    }

    /// Bilinearly sample world-space Z elevation at normalized tile coordinates `(u, v)`.
    pub(crate) fn sample_height(&self, u: f32, v: f32) -> f32 {
        let res = self.resolution as usize;
        if res < 2 || self.samples.len() < res * res {
            return self.min_z;
        }
        let max_idx = res - 1;
        let fx = u.clamp(0.0, 1.0) * max_idx as f32;
        let fy = v.clamp(0.0, 1.0) * max_idx as f32;
        let x0 = (fx.floor() as usize).min(max_idx);
        let y0 = (fy.floor() as usize).min(max_idx);
        let x1 = (x0 + 1).min(max_idx);
        let y1 = (y0 + 1).min(max_idx);
        let tx = (fx - x0 as f32).clamp(0.0, 1.0);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);
        let h00 = self.grid_height(x0, y0);
        let h10 = self.grid_height(x1, y0);
        let h01 = self.grid_height(x0, y1);
        let h11 = self.grid_height(x1, y1);
        let hx0 = h00 + (h10 - h00) * tx;
        let hx1 = h01 + (h11 - h01) * tx;
        hx0 + (hx1 - hx0) * ty
    }

    /// Estimate the upward-facing unit surface normal in right-handed Z-up space at `(u, v)`.
    pub(crate) fn sample_normal(&self, u: f32, v: f32) -> Vec3 {
        if self.resolution < 2 || !self.tile_size.is_finite() || self.tile_size <= 0.0 {
            return Vec3::Z;
        }
        let uc = u.clamp(0.0, 1.0);
        let vc = v.clamp(0.0, 1.0);
        let step = 1.0 / (self.resolution - 1) as f32;
        let u0 = (uc - step).max(0.0);
        let u1 = (uc + step).min(1.0);
        let v0 = (vc - step).max(0.0);
        let v1 = (vc + step).min(1.0);
        let dx = (u1 - u0) * self.tile_size;
        let dy = (v1 - v0) * self.tile_size;
        let dh_dx = if dx > 0.0 {
            (self.sample_height(u1, vc) - self.sample_height(u0, vc)) / dx
        } else {
            0.0
        };
        let dh_dy = if dy > 0.0 {
            (self.sample_height(uc, v1) - self.sample_height(uc, v0)) / dy
        } else {
            0.0
        };
        let n = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
        if n == Vec3::ZERO { Vec3::Z } else { n }
    }
}

/// Complete compilation inputs for [`compile_world`].
#[derive(Debug, Clone)]
pub struct WorldCompileInput {
    /// Map stem (e.g. `"ironvalley"`).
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
    /// Prop `.glb` bytes available at compile time, keyed by VFS path.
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

    /// Bake the `.egwnav` bot navigation mesh into this world (as `[world]` pack builds do),
    /// setting `manifest.navmesh_path` and adding `maps/<name>.egwnav` to [`Self::extra_files`].
    /// Built-in worlds call this before packaging so bots path-find instead of walking straight
    /// lines into walls. A world with no terrain and no collision is left unchanged.
    pub fn bake_navmesh(&mut self) -> Result<(), String> {
        if self.manifest.tiles.is_empty() && self.manifest.collision_brushes.is_empty() {
            return Ok(());
        }
        let (path, bytes) = crate::navmesh::bake_nav_for_compiled_world(
            &mut self.manifest,
            &self.heightfield_files,
            &crate::navmesh::NavBakeConfig::default(),
        )
        .map_err(|e| format!("bake navmesh: {e}"))?;
        self.extra_files
            .retain(|(existing, _)| !existing.eq_ignore_ascii_case(&path));
        self.extra_files.push((path, bytes));
        self.refresh_manifest_toml()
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
    let mut inline_surface_faces: Vec<EgwInlineBrushFace> = Vec::new();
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
            } else if classname.eq_ignore_ascii_case("egw_scenario_zone") {
                // The pack assembler bakes these bounds into the scenario.
                continue;
            } else if is_volume_marker_entity(classname) {
                let bounds = compute_entity_brush_bounds(&ent.brushes);
                entity_blocks.push(format_volume_marker_entity_block(ent, bounds));
            } else if !ent.brushes.is_empty() {
                let model_idx = inline_models.len() + 1;
                let origin_brush_center = ent
                    .brushes
                    .iter()
                    .find(|b| is_origin_brush(b) && b.mins.is_finite() && b.maxs.is_finite())
                    .map(|b| (b.mins + b.maxs) * 0.5);
                let explicit_origin = ent
                    .properties
                    .get("origin")
                    .and_then(|raw| parse_vec3(raw))
                    .filter(|v| v.is_finite());
                let origin_offset = origin_brush_center
                    .or(explicit_origin)
                    .unwrap_or(Vec3::ZERO);

                let mut m_mins = Vec3::splat(f32::INFINITY);
                let mut m_maxs = Vec3::splat(f32::NEG_INFINITY);
                let mut brushes = Vec::with_capacity(ent.brushes.len());
                for brush in &ent.brushes {
                    if is_origin_brush(brush) {
                        continue;
                    }
                    let compiled = map_brush_to_egw_shifted(brush, origin_offset);
                    let b_mins = Vec3::from_array(compiled.mins);
                    let b_maxs = Vec3::from_array(compiled.maxs);
                    m_mins = m_mins.min(b_mins);
                    m_maxs = m_maxs.max(b_maxs);
                    world_mins = world_mins.min(b_mins + origin_offset);
                    world_maxs = world_maxs.max(b_maxs + origin_offset);
                    if let (Ok(model_u32), Ok(brush_u32)) =
                        (u32::try_from(model_idx), u32::try_from(brushes.len()))
                    {
                        inline_surface_faces.extend(textured_inline_brush_faces(
                            model_u32,
                            brush_u32,
                            brush,
                            origin_offset,
                        ));
                    }
                    brushes.push(compiled);
                }
                if !m_mins.is_finite() || !m_maxs.is_finite() {
                    m_mins = Vec3::ZERO;
                    m_maxs = Vec3::ZERO;
                }
                inline_models.push(EgwInlineModel {
                    mins: m_mins.to_array(),
                    maxs: m_maxs.to_array(),
                    brushes,
                });
                entity_blocks.push(format_inline_entity_block(
                    ent,
                    model_idx,
                    origin_brush_center,
                ));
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
            layer_surface_flags: resolve_compiled_layer_surface_flags(
                &hf.material_layers,
                hf.splat_path.is_some(),
                &input.materials,
            ),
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
        scenario: None,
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

    let mut extra_files = Vec::new();
    if !surface_faces.is_empty() || !inline_surface_faces.is_empty() {
        let table = EgwSurfaceTable {
            version: EGW_SURFACE_FORMAT_VERSION,
            faces: surface_faces,
            inline_faces: inline_surface_faces,
        };
        let mut text = table
            .to_toml_string()
            .map_err(|e| format!("failed to serialize brush surfaces: {e}"))?;
        // Pretty TOML puts every UV component on its own line. Keep existing
        // packs byte-identical unless that whitespace exceeds the runtime cap.
        if text.len() > etgold_bsp::MAX_EGW_SURFACE_BYTES {
            text = toml::to_string(&table)
                .map_err(|e| format!("failed to compact brush surfaces: {e}"))?;
        }
        if text.len() > etgold_bsp::MAX_EGW_SURFACE_BYTES {
            text = compact_surface_toml(&text);
        }
        if text.len() > etgold_bsp::MAX_EGW_SURFACE_BYTES {
            return Err(format!(
                "compiled .egwsurf is {} bytes after compaction, limit is {} bytes",
                text.len(),
                etgold_bsp::MAX_EGW_SURFACE_BYTES
            ));
        }
        let decoded = EgwSurfaceTable::parse(&text)
            .map_err(|e| format!("compiled brush surfaces failed validation: {e}"))?;
        if decoded != table {
            return Err("compiled brush surfaces changed during serialization".into());
        }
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

/// Compact the serializer's single-line assignments for dense maps. Only UV arrays
/// contain numeric lists. Keep string values (including spaces in shader paths) verbatim.
fn compact_surface_toml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines().filter(|line| !line.is_empty()) {
        if let Some((key, value)) = line.split_once(" = ") {
            out.push_str(key);
            out.push('=');
            if matches!(key, "s" | "t") {
                // The TOML reader accepts whole numbers for f32 components.
                let list = value.replace(", ", ",");
                out.push_str(&list.replace(".0,", ",").replace(".0]", "]"));
            } else {
                out.push_str(value);
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

fn resolve_compiled_layer_surface_flags(
    material_layers: &[String],
    has_splat: bool,
    materials: &[EgwMaterialRef],
) -> Vec<u32> {
    let flags: Vec<u32> = if material_layers.is_empty() {
        if !has_splat {
            return Vec::new();
        }
        materials
            .iter()
            .take(MAX_EGW_MATERIAL_LAYERS_PER_TILE)
            .map(|m| m.surface_flags)
            .collect()
    } else {
        material_layers
            .iter()
            .take(MAX_EGW_MATERIAL_LAYERS_PER_TILE)
            .map(|name| {
                materials
                    .iter()
                    .find(|m| m.name == *name)
                    .or_else(|| materials.iter().find(|m| m.name.eq_ignore_ascii_case(name)))
                    .map_or(0, |m| m.surface_flags)
            })
            .collect()
    };
    if flags.iter().any(|&f| f != 0) {
        flags
    } else {
        Vec::new()
    }
}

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

fn textured_inline_brush_faces(
    model: u32,
    brush_index: u32,
    brush: &MapBrush,
    origin_offset: Vec3,
) -> Vec<EgwInlineBrushFace> {
    brush
        .planes
        .iter()
        .enumerate()
        .filter_map(|(plane, p)| {
            let tex = p.tex?;
            if !is_textured_face_shader(&p.shader) {
                return None;
            }
            let mut s = tex.s;
            let mut t = tex.t;
            if origin_offset != Vec3::ZERO {
                s[3] += Vec3::new(s[0], s[1], s[2]).dot(origin_offset);
                t[3] += Vec3::new(t[0], t[1], t[2]).dot(origin_offset);
            }
            Some(EgwInlineBrushFace {
                model,
                brush: brush_index,
                plane: u32::try_from(plane).ok()?,
                shader: p.shader.trim().to_owned(),
                s,
                t,
            })
        })
        .collect()
}

fn is_origin_brush(brush: &MapBrush) -> bool {
    !brush.planes.is_empty()
        && brush.planes.iter().all(|p| {
            let lower = p.shader.trim().to_ascii_lowercase();
            matches!(lower.rsplit('/').next(), Some("origin"))
        })
}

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

/// `common/clip` / `common/playerclip`: invisible movement-only clip (W:ET `surfaceparm
/// playerclip` + `nonsolid`), so shots, impact marks and line of sight pass through it.
fn is_player_clip_shader(shader: &str) -> bool {
    let lower = shader.trim().to_ascii_lowercase();
    matches!(lower.rsplit('/').next(), Some("clip" | "playerclip"))
}

fn is_ladder_shader(shader: &str) -> bool {
    let lower = shader.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "common/ladder"
            | "textures/common/ladder"
            | "common/clip_ladder"
            | "textures/common/clip_ladder"
    )
}

fn map_brush_to_egw(brush: &MapBrush) -> EgwCollisionBrush {
    map_brush_to_egw_shifted(brush, Vec3::ZERO)
}

fn map_brush_to_egw_shifted(brush: &MapBrush, origin_offset: Vec3) -> EgwCollisionBrush {
    let shifted_mins = brush.mins - origin_offset;
    let shifted_maxs = brush.maxs - origin_offset;
    let mut planes: Vec<EgwBrushPlane> = brush
        .planes
        .iter()
        .map(|p| {
            let mut flags = if is_nodraw_brush_shader(&p.shader) {
                SURF_NODRAW
            } else {
                0
            };
            // Honour explicit slick faces without inferring movement from a texture name.
            flags |= p.surface_flags & SURF_SLICK;
            if is_ladder_shader(&p.shader) {
                flags |= SURF_LADDER | SURF_NODRAW;
            }
            EgwBrushPlane {
                normal: p.normal.to_array(),
                dist: p.dist - p.normal.dot(origin_offset),
                surface_flags: flags,
            }
        })
        .collect();
    let all_nodraw = !brush.planes.is_empty()
        && brush
            .planes
            .iter()
            .all(|p| is_nodraw_brush_shader(&p.shader));
    let any_ladder = brush.planes.iter().any(|p| is_ladder_shader(&p.shader));
    let contents = if brush.planes.iter().any(|p| is_water_shader(&p.shader)) {
        CONTENTS_WATER
    } else if any_ladder
        || (!brush.planes.is_empty()
            && brush
                .planes
                .iter()
                .all(|p| is_player_clip_shader(&p.shader)))
    {
        CONTENTS_PLAYERCLIP
    } else {
        CONTENTS_SOLID
    };
    // Axial bevels (q3map `AddBrushBevels`): tangent planes at the exact vertex bounds so box
    // traces do not snag beyond the corners of rotated / sloped brushes.
    if shifted_mins.is_finite() && shifted_maxs.is_finite() {
        for (axis, dist) in [
            (Vec3::X, shifted_maxs.x),
            (Vec3::NEG_X, -shifted_mins.x),
            (Vec3::Y, shifted_maxs.y),
            (Vec3::NEG_Y, -shifted_mins.y),
            (Vec3::Z, shifted_maxs.z),
            (Vec3::NEG_Z, -shifted_mins.z),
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
        mins: shifted_mins.to_array(),
        maxs: shifted_maxs.to_array(),
        contents,
        planes,
    }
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
/// map directory without a `pack.toml` (e.g. `maps/ironvalley`).
pub const BUILTIN_WORLDS: &[&str] = &["ironvalley"];

/// The one fallback for procedural showcase directories. A normal authored
/// pack always wins, even when it has the same directory name.
pub(crate) fn compile_builtin_world(pack_dir: &Path) -> Option<Result<CompiledWorld, String>> {
    if pack_dir.join(crate::MANIFEST_FILE).exists() {
        return None;
    }
    match pack_dir.file_name()?.to_str()? {
        "ironvalley" => Some(crate::showcase::compile_iron_valley_from(Some(pack_dir))),
        _ => None,
    }
}

/// Compile the built-in world named by `pack_dir`'s last path component into
/// `<out_dir>/<name>.pk3`; `None` when `pack_dir` does not name a built-in world.
pub fn build_builtin_world(
    pack_dir: &Path,
    out_dir: &Path,
) -> Option<Result<BuildReport, ModkitError>> {
    let name = pack_dir.file_name()?.to_str()?;
    let compiled = compile_builtin_world(pack_dir)?;
    Some(
        compiled
            .map_err(ModkitError::Content)
            .and_then(|mut world| {
                world.bake_navmesh().map_err(ModkitError::Content)?;
                write_compiled_world_pk3(&world, &out_dir.join(format!("{name}.pk3")))
            }),
    )
}
