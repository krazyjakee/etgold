//! Offline tiled navigation mesh (`.egwnav` / `ENAV1`) baker for ETGold Worlds.
//!
//! Rasterizes `.egw` terrain heightfields, worldspawn collision brushes, and compiled `col_*`
//! prop hulls via [`EgwCollisionWorld`] using exact id Tech 3 / W:ET agent dimensions, producing
//! deterministic, bounded tiled convex polygons with intra-tile/cross-tile portal links,
//! per-polygon obstacle clearance radii, and off-mesh ladder/stair/drop links.
//!
//! Pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed Z-up `f32`** Quake units.

mod config;
mod offmesh;
mod poly_builder;
#[cfg(test)]
mod tests;
mod voxelizer;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use etgold_bsp::navmesh::{ENAV_FORMAT_VERSION, EgwNavMesh, MAX_NAV_OFFMESH_LINKS};
use etgold_bsp::{EgwHeightfieldTileData, EgwManifest, MAX_EGW_MANIFEST_BYTES, MAX_EGWBIN_BYTES};
use etgold_physics::{EgwCollisionWorld, EgwHeightfieldData};
use glam::Vec3;

use config::CellSpan;
pub use config::{
    DEFAULT_AGENT_CROUCH_HEIGHT, DEFAULT_AGENT_HEIGHT, DEFAULT_AGENT_RADIUS, DEFAULT_CELL_SIZE,
    DEFAULT_MAX_CELLS_PER_TILE_AXIS, DEFAULT_MAX_DROP_HEIGHT, DEFAULT_MAX_STAIR_LINK_HEIGHT,
    DEFAULT_MIN_WALK_NORMAL, DEFAULT_NAV_TILE_SIZE, DEFAULT_STEP_HEIGHT, DEFAULT_VEHICLE_CLEARANCE,
    DEFAULT_VEHICLE_MIN_NORMAL, NavBakeConfig, NavBakeReport,
};
use offmesh::{collect_ladder_offmesh_links, collect_step_and_drop_offmesh_links};
use poly_builder::{build_portal_links, build_tiles_from_spans, compute_nav_world_bounds};
use voxelizer::{
    collect_bridge_objective_brushes, collect_doorway_volumes, compute_clearance_and_vehicle_flags,
    compute_tile_grid, connect_span_neighbors, index_brushes_by_tile, sample_column,
};

use crate::{EntrySource, MANIFEST_FILE, ModkitError, io_err};

/// Deterministically bake a tiled [`EgwNavMesh`] (`ENAV1`) from an `.egw` manifest and its
/// decoded `EHF1` heightfield tiles using [`EgwCollisionWorld`].
///
/// # Errors
/// Returns an error string if the configuration or inputs are invalid or fail navmesh validation.
pub fn bake_navmesh(
    manifest: &EgwManifest,
    heightfields: &[EgwHeightfieldTileData],
    config: &NavBakeConfig,
) -> Result<EgwNavMesh, String> {
    bake_navmesh_with_road_mask(manifest, heightfields, config, None)
}

/// Same as [`bake_navmesh`] with an optional world-aligned grayscale road mask (`>= 128` marks
/// paved/graded roads and vehicle bridge decks for `NAV_AREA_ROAD_VEHICLE` tagging).
///
/// # Errors
/// Returns an error string if the configuration or inputs are invalid or fail navmesh validation.
pub fn bake_navmesh_with_road_mask(
    manifest: &EgwManifest,
    heightfields: &[EgwHeightfieldTileData],
    config: &NavBakeConfig,
    road_mask: Option<&image::GrayImage>,
) -> Result<EgwNavMesh, String> {
    config.validate()?;
    if manifest.tiles.len() != heightfields.len() {
        return Err(format!(
            "manifest declares {} tiles but {} heightfields were supplied",
            manifest.tiles.len(),
            heightfields.len()
        ));
    }

    let bridge_brushes = collect_bridge_objective_brushes(manifest);
    let owned_bake_manifest = if bridge_brushes.is_empty() {
        None
    } else {
        let mut cloned = manifest.clone();
        cloned.collision_brushes.extend(bridge_brushes);
        Some(cloned)
    };
    let bake_manifest = owned_bake_manifest.as_ref().unwrap_or(manifest);

    let paired_tiles: Vec<EgwHeightfieldData> = bake_manifest
        .tiles
        .iter()
        .cloned()
        .zip(heightfields.iter().cloned())
        .map(|(tile, data)| EgwHeightfieldData::new(tile, data))
        .collect();
    let world = EgwCollisionWorld::from_manifest(bake_manifest, paired_tiles);

    let Some(grid) = compute_tile_grid(bake_manifest, config) else {
        let empty = EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [manifest.world_mins[0], manifest.world_mins[1]],
            tile_size: config.tile_size.unwrap_or(DEFAULT_NAV_TILE_SIZE),
            grid_dims: [0, 0],
            agent_radius: config.agent_radius,
            agent_height: config.agent_height,
            agent_crouch_height: config.agent_crouch_height,
            max_step_height: config.max_step_height,
            world_mins: Vec3::from_array(manifest.world_mins),
            world_maxs: Vec3::from_array(manifest.world_maxs),
            tiles: Vec::new(),
            offmesh_links: Vec::new(),
        };
        empty.validate().map_err(|e| e.to_string())?;
        return Ok(empty);
    };

    let global_cols = grid.cols * grid.cells_per_tile;
    let global_rows = grid.rows * grid.cells_per_tile;
    let total_cells = global_cols * global_rows;

    let tile_brushes =
        index_brushes_by_tile(bake_manifest, &grid, config.agent_radius + grid.cell_size);
    let door_volumes = collect_doorway_volumes(bake_manifest);

    let mut columns: Vec<Vec<CellSpan>> = Vec::with_capacity(total_cells);
    for gy in 0..global_rows {
        let ty = gy / grid.cells_per_tile;
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            let tx = gx / grid.cells_per_tile;
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let brushes_in_tile = &tile_brushes[ty * grid.cols + tx];
            let spans = sample_column(
                &world,
                bake_manifest,
                heightfields,
                brushes_in_tile,
                &door_volumes,
                wx,
                wy,
                grid.min_z,
                grid.max_z,
                config,
            );
            columns.push(spans);
        }
    }

    connect_span_neighbors(
        &world,
        bake_manifest,
        &tile_brushes,
        &grid,
        global_cols,
        global_rows,
        config,
        &mut columns,
    );

    let mask_bounds = if road_mask.is_some() && !manifest.tiles.is_empty() {
        let mut lo = [f32::INFINITY; 2];
        let mut hi = [f32::NEG_INFINITY; 2];
        for t in &manifest.tiles {
            lo[0] = lo[0].min(t.origin_xy[0]);
            lo[1] = lo[1].min(t.origin_xy[1]);
            hi[0] = hi[0].max(t.origin_xy[0] + t.tile_size);
            hi[1] = hi[1].max(t.origin_xy[1] + t.tile_size);
        }
        Some((lo, hi))
    } else {
        None
    };
    let mask_sampler = road_mask.zip(mask_bounds).map(|(img, (lo, hi))| {
        let w = img.width().max(1);
        let h = img.height().max(1);
        let span_x = (hi[0] - lo[0]).max(1.0);
        let span_y = (hi[1] - lo[1]).max(1.0);
        move |wx: f32, wy: f32, _z: f32| -> bool {
            let u = ((wx - lo[0]) / span_x).clamp(0.0, 1.0);
            let v = ((wy - lo[1]) / span_y).clamp(0.0, 1.0);
            let px = ((u * (w - 1) as f32).round() as u32).min(w - 1);
            let py = ((v * (h - 1) as f32).round() as u32).min(h - 1);
            img.get_pixel(px, py).0[0] >= 128
        }
    });
    let road_surface: Option<&dyn Fn(f32, f32, f32) -> bool> = if let Some(ref f) = mask_sampler {
        Some(f)
    } else if manifest
        .name
        .eq_ignore_ascii_case(crate::showcase::IRON_VALLEY_MAP_NAME)
    {
        Some(&crate::showcase::is_iron_valley_road_or_bridge)
    } else {
        None
    };
    compute_clearance_and_vehicle_flags(
        &grid,
        global_cols,
        global_rows,
        config,
        road_surface,
        &mut columns,
    );

    let (mut tiles, poly_rects, rect_spans) =
        build_tiles_from_spans(&grid, global_cols, config, &mut columns);

    build_portal_links(
        &grid,
        global_cols,
        &columns,
        &poly_rects,
        &rect_spans,
        &mut tiles,
    );

    let (world_mins, world_maxs) = compute_nav_world_bounds(manifest, &tiles);

    let mut mesh = EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: grid.origin_xy,
        tile_size: grid.tile_size,
        grid_dims: [grid.cols as u16, grid.rows as u16],
        agent_radius: config.agent_radius,
        agent_height: config.agent_height,
        agent_crouch_height: config.agent_crouch_height,
        max_step_height: config.max_step_height,
        world_mins,
        world_maxs,
        tiles,
        offmesh_links: Vec::new(),
    };

    let mut offmesh_links = Vec::new();
    collect_ladder_offmesh_links(manifest, &mesh, grid.cell_size, config, &mut offmesh_links);
    collect_step_and_drop_offmesh_links(
        &world,
        &grid,
        global_cols,
        global_rows,
        &columns,
        config,
        &mut offmesh_links,
    );
    offmesh_links.truncate(MAX_NAV_OFFMESH_LINKS);
    mesh.offmesh_links = offmesh_links;

    mesh.validate().map_err(|e| e.to_string())?;
    Ok(mesh)
}

/// Bakes and encodes the `.egwnav` binary for a compiled world, updating `manifest.navmesh_path`
/// and returning `(vfs_path, bytes)` ready to add to a `.pk3` or loose build.
///
/// # Errors
/// Returns [`ModkitError::Content`] if heightfield decoding, baking, or encoding fails.
pub fn bake_nav_for_compiled_world(
    manifest: &mut EgwManifest,
    heightfield_files: &[(String, Vec<u8>)],
    config: &NavBakeConfig,
) -> Result<(String, Vec<u8>), ModkitError> {
    bake_nav_for_compiled_world_with_road_mask(manifest, heightfield_files, config, None)
}

/// Same as [`bake_nav_for_compiled_world`] with an optional world-aligned grayscale road mask.
///
/// # Errors
/// Returns [`ModkitError::Content`] if heightfield decoding, baking, or encoding fails.
pub fn bake_nav_for_compiled_world_with_road_mask(
    manifest: &mut EgwManifest,
    heightfield_files: &[(String, Vec<u8>)],
    config: &NavBakeConfig,
    road_mask: Option<&image::GrayImage>,
) -> Result<(String, Vec<u8>), ModkitError> {
    let mut heightfields = Vec::with_capacity(manifest.tiles.len());
    for tile in &manifest.tiles {
        let target_lower = tile.height_path.to_ascii_lowercase();
        let (_, ehf_bytes) = heightfield_files
            .iter()
            .find(|(p, _)| p.to_ascii_lowercase() == target_lower)
            .ok_or_else(|| {
                ModkitError::Content(format!(
                    "missing compiled EHF1 heightfield '{}' while baking navmesh",
                    tile.height_path
                ))
            })?;
        let decoded = EgwHeightfieldTileData::decode_ehf(ehf_bytes).map_err(|e| {
            ModkitError::Content(format!("invalid EHF1 '{}': {e}", tile.height_path))
        })?;
        heightfields.push(decoded);
    }

    let mesh = bake_navmesh_with_road_mask(manifest, &heightfields, config, road_mask)
        .map_err(ModkitError::Content)?;
    let bytes = mesh
        .encode()
        .map_err(|e| ModkitError::Content(format!("encode navmesh: {e}")))?;
    let vfs_path = EgwNavMesh::vfs_path(&manifest.name);
    manifest.navmesh_path = Some(vfs_path.clone());
    Ok((vfs_path, bytes))
}

/// Bake a `.egwnav` navigation mesh for a `[world]` pack directory, built-in world directory,
/// or standalone `.egw` manifest file using default W:ET agent parameters and write it to `out_path`.
///
/// # Errors
/// Returns [`ModkitError`] if loading, baking, encoding, or writing fails.
pub fn bake_nav_for_pack(pack_dir: &Path, out_path: &Path) -> Result<NavBakeReport, ModkitError> {
    bake_nav_for_pack_with_config(pack_dir, out_path, &NavBakeConfig::default())
}

/// Same as [`bake_nav_for_pack`] with custom [`NavBakeConfig`] baking parameters.
///
/// # Errors
/// Returns [`ModkitError`] if loading, baking, encoding, or writing fails.
pub fn bake_nav_for_pack_with_config(
    pack_dir: &Path,
    out_path: &Path,
    config: &NavBakeConfig,
) -> Result<NavBakeReport, ModkitError> {
    let (manifest, heightfields) = load_world_inputs(pack_dir)?;
    let mesh = bake_navmesh(&manifest, &heightfields, config).map_err(ModkitError::Content)?;
    let bytes = mesh
        .encode()
        .map_err(|e| ModkitError::Content(format!("encode navmesh: {e}")))?;

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    fs::write(out_path, &bytes).map_err(io_err(out_path))?;

    let mut cross_tile_link_count = 0usize;
    for (tile_idx, tile) in mesh.tiles.iter().enumerate() {
        for link in &tile.links {
            if usize::from(link.target.tile_idx) != tile_idx {
                cross_tile_link_count += 1;
            }
        }
    }

    Ok(NavBakeReport {
        out_path: out_path.to_owned(),
        map_name: manifest.name.clone(),
        tile_count: mesh.tiles.len(),
        poly_count: mesh.total_polys(),
        link_count: mesh.total_links(),
        cross_tile_link_count,
        offmesh_link_count: mesh.offmesh_links.len(),
        byte_size: bytes.len(),
    })
}

fn load_world_inputs(
    pack_or_egw: &Path,
) -> Result<(EgwManifest, Vec<EgwHeightfieldTileData>), ModkitError> {
    if pack_or_egw.is_file() {
        let meta = fs::metadata(pack_or_egw).map_err(io_err(pack_or_egw))?;
        if meta.len() > MAX_EGW_MANIFEST_BYTES as u64 {
            return Err(ModkitError::Content(format!(
                "'{}' exceeds MAX_EGW_MANIFEST_BYTES ({MAX_EGW_MANIFEST_BYTES})",
                pack_or_egw.display()
            )));
        }
        let text = fs::read_to_string(pack_or_egw).map_err(io_err(pack_or_egw))?;
        // Binary instance/brush sidecar beside the manifest (`maps/<map>.egwbin`).
        let sidecar_path = pack_or_egw.with_extension("egwbin");
        let sidecar = if sidecar_path.is_file() {
            let len = fs::metadata(&sidecar_path)
                .map_err(io_err(&sidecar_path))?
                .len();
            if len > MAX_EGWBIN_BYTES as u64 {
                return Err(ModkitError::Content(format!(
                    "'{}' exceeds MAX_EGWBIN_BYTES ({MAX_EGWBIN_BYTES})",
                    sidecar_path.display()
                )));
            }
            Some(fs::read(&sidecar_path).map_err(io_err(&sidecar_path))?)
        } else {
            None
        };
        let manifest = EgwManifest::parse_with_sidecar(&text, sidecar.as_deref())
            .map_err(|e| ModkitError::Content(format!("parse '{}': {e}", pack_or_egw.display())))?;
        let parent = pack_or_egw.parent().unwrap_or_else(|| Path::new("."));
        let root = if parent
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("maps"))
        {
            parent.parent().unwrap_or(parent)
        } else {
            parent
        };
        let mut heightfields = Vec::with_capacity(manifest.tiles.len());
        for tile in &manifest.tiles {
            let hf_path = root.join(&tile.height_path);
            let bytes = fs::read(&hf_path).map_err(io_err(&hf_path))?;
            let decoded = EgwHeightfieldTileData::decode_ehf(&bytes).map_err(|e| {
                ModkitError::Content(format!("invalid EHF1 '{}': {e}", hf_path.display()))
            })?;
            heightfields.push(decoded);
        }
        return Ok((manifest, heightfields));
    }

    let manifest_path = pack_or_egw.join(MANIFEST_FILE);
    if manifest_path.exists() {
        let (pack_manifest, contents) = crate::assemble_pack_contents(pack_or_egw)?;
        let world = pack_manifest.world.as_ref().ok_or_else(|| {
            ModkitError::Content(format!(
                "{} does not define a [world] table",
                manifest_path.display()
            ))
        })?;
        let egw_key = format!("maps/{}.egw", world.map);
        let egw_bytes = read_contents_ci(&contents.files, &egw_key)?;
        let egw_text = std::str::from_utf8(&egw_bytes)
            .map_err(|e| ModkitError::Content(format!("'{egw_key}' is not UTF-8: {e}")))?;
        let sidecar_key = EgwManifest::sidecar_vfs_path(&world.map);
        let sidecar = if contents
            .files
            .keys()
            .any(|k| k.eq_ignore_ascii_case(&sidecar_key))
        {
            Some(read_contents_ci(&contents.files, &sidecar_key)?)
        } else {
            None
        };
        let manifest = EgwManifest::parse_with_sidecar(egw_text, sidecar.as_deref())
            .map_err(|e| ModkitError::Content(format!("invalid compiled '{egw_key}': {e}")))?;
        let mut heightfields = Vec::with_capacity(manifest.tiles.len());
        for tile in &manifest.tiles {
            let bytes = read_contents_ci(&contents.files, &tile.height_path)?;
            let decoded = EgwHeightfieldTileData::decode_ehf(&bytes).map_err(|e| {
                ModkitError::Content(format!("invalid EHF1 '{}': {e}", tile.height_path))
            })?;
            heightfields.push(decoded);
        }
        return Ok((manifest, heightfields));
    }

    if let Some(name) = pack_or_egw
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|name| crate::world::BUILTIN_WORLDS.contains(name))
    {
        let compiled = match name {
            "ironvalley" => crate::showcase::compile_iron_valley_from(Some(pack_or_egw))
                .map_err(ModkitError::Content)?,
            _ => unreachable!(),
        };
        let mut heightfields = Vec::with_capacity(compiled.manifest.tiles.len());
        for tile in &compiled.manifest.tiles {
            let target_lower = tile.height_path.to_ascii_lowercase();
            let (_, bytes) = compiled
                .heightfield_files
                .iter()
                .find(|(p, _)| p.to_ascii_lowercase() == target_lower)
                .ok_or_else(|| {
                    ModkitError::Content(format!(
                        "missing compiled heightfield '{}'",
                        tile.height_path
                    ))
                })?;
            let decoded = EgwHeightfieldTileData::decode_ehf(bytes).map_err(|e| {
                ModkitError::Content(format!("invalid EHF1 '{}': {e}", tile.height_path))
            })?;
            heightfields.push(decoded);
        }
        return Ok((compiled.manifest, heightfields));
    }

    let _ = fs::read_to_string(&manifest_path).map_err(io_err(&manifest_path))?;
    Err(ModkitError::Content(format!(
        "unsupported world input '{}'",
        pack_or_egw.display()
    )))
}

fn read_contents_ci(
    files: &BTreeMap<String, EntrySource>,
    target: &str,
) -> Result<Vec<u8>, ModkitError> {
    let lower = target.to_ascii_lowercase();
    let (_, src) = files
        .iter()
        .find(|(k, _)| k.to_ascii_lowercase() == lower)
        .ok_or_else(|| ModkitError::Content(format!("missing packaged file '{target}'")))?;
    match src {
        EntrySource::Bytes(bytes) => Ok(bytes.clone()),
        EntrySource::File(path) => fs::read(path).map_err(io_err(path)),
    }
}
