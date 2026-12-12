//! Offline tiled navigation mesh (`.egwnav` / `ENAV1`) baking wrappers for `etgold-modkit`.
//!
//! Delegates all EGW and IBSP v47 voxelization, polygon building, portal linking, and off-mesh
//! link generation to the shared Bevy-free [`etgold_nav`] domain crate while providing pack/file
//! loading, optional grayscale road-mask sampling, and CLI validation entry points.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use etgold_bsp::navmesh::EgwNavMesh;
use etgold_bsp::{
    EgwHeightfieldCutoutMask, EgwHeightfieldTileData, EgwManifest, MAX_EGW_MANIFEST_BYTES,
    MAX_EGWBIN_BYTES,
};
pub use etgold_nav::{
    DEFAULT_AGENT_CROUCH_HEIGHT, DEFAULT_AGENT_HEIGHT, DEFAULT_AGENT_PRONE_HEIGHT,
    DEFAULT_AGENT_RADIUS, DEFAULT_BSP_CELL_SIZE, DEFAULT_CELL_SIZE, DEFAULT_MAX_AUTO_TILE_SIZE,
    DEFAULT_MAX_CELLS_PER_TILE_AXIS, DEFAULT_MAX_DROP_HEIGHT, DEFAULT_MAX_STAIR_LINK_HEIGHT,
    DEFAULT_MIN_WALK_NORMAL, DEFAULT_NAV_TILE_SIZE, DEFAULT_STEP_HEIGHT, DEFAULT_VEHICLE_CLEARANCE,
    DEFAULT_VEHICLE_MIN_NORMAL, NavBakeBudget, NavBakeConfig, NavBakeError, NavBakeReport,
    NavMeshStats, bake_bsp_navmesh, bake_bsp_navmesh_bytes, bake_egw_navmesh,
    bake_egw_navmesh_with_cutouts_and_road_surface, bake_egw_navmesh_with_road_surface,
};

use crate::{EntrySource, MANIFEST_FILE, ModkitError, io_err};

/// Hard upper bound on a single `.bsp` file read by `etgold-modkit bake-bsp-nav` (256 MiB).
const MAX_BSP_INPUT_BYTES: u64 = 256 * 1024 * 1024;

/// Deterministically bake a tiled [`EgwNavMesh`] (`ENAV1`) from an `.egw` manifest and its
/// decoded `EHF1` heightfield tiles via [`etgold_nav`].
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
    bake_navmesh_with_cutouts_and_road_mask(manifest, heightfields, None, config, road_mask)
}

/// Same as [`bake_navmesh_with_road_mask`] with optional per-tile `ECM1` terrain cutout masks so
/// subterranean tunnel portals stay open during navmesh baking.
///
/// # Errors
/// Returns an error string if the configuration or inputs are invalid or fail navmesh validation.
pub fn bake_navmesh_with_cutouts_and_road_mask(
    manifest: &EgwManifest,
    heightfields: &[EgwHeightfieldTileData],
    cutouts: Option<&[Option<EgwHeightfieldCutoutMask>]>,
    config: &NavBakeConfig,
    road_mask: Option<&image::GrayImage>,
) -> Result<EgwNavMesh, String> {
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

    bake_egw_navmesh_with_cutouts_and_road_surface(
        manifest,
        heightfields,
        cutouts,
        config,
        road_surface,
    )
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
    bake_nav_for_compiled_world_with_cutouts_and_road_mask(
        manifest,
        heightfield_files,
        None,
        config,
        road_mask,
    )
}

/// Same as [`bake_nav_for_compiled_world_with_road_mask`] with optional per-tile `ECM1` terrain
/// cutout masks so tunnel portals stay open during navmesh baking.
///
/// # Errors
/// Returns [`ModkitError::Content`] if heightfield decoding, baking, or encoding fails.
pub fn bake_nav_for_compiled_world_with_cutouts_and_road_mask(
    manifest: &mut EgwManifest,
    heightfield_files: &[(String, Vec<u8>)],
    cutouts: Option<&[Option<EgwHeightfieldCutoutMask>]>,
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

    let mesh = bake_navmesh_with_cutouts_and_road_mask(
        manifest,
        &heightfields,
        cutouts,
        config,
        road_mask,
    )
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

    write_navmesh_bytes(out_path, &bytes)?;

    let stats = NavMeshStats::from_mesh(&mesh);
    Ok(NavBakeReport {
        out_path: out_path.to_owned(),
        map_name: manifest.name.clone(),
        tile_count: stats.tile_count,
        poly_count: stats.poly_count,
        link_count: stats.link_count,
        cross_tile_link_count: stats.cross_tile_link_count,
        offmesh_link_count: stats.offmesh_link_count,
        byte_size: bytes.len(),
    })
}

/// Offline IBSP v47 `.bsp` navmesh baker and validator (`etgold-modkit bake-bsp-nav <map.bsp>`).
///
/// Parses `bsp_path`, bakes an `ENAV1` tiled navmesh via [`etgold_nav::bake_bsp_navmesh_bytes`],
/// validates the encoded payload via round-trip decoding, and writes `<out_path>` (defaulting to
/// `bsp_path.with_extension("egwnav")`).
///
/// # Errors
/// Returns [`ModkitError`] if reading, parsing, baking, validation, or writing fails.
pub fn bake_bsp_nav_file(
    bsp_path: &Path,
    out_path: Option<&Path>,
    config: &NavBakeConfig,
) -> Result<(NavBakeReport, NavMeshStats), ModkitError> {
    let meta = fs::metadata(bsp_path).map_err(io_err(bsp_path))?;
    if !meta.is_file() {
        return Err(ModkitError::Content(format!(
            "'{}' is not a regular .bsp file",
            bsp_path.display()
        )));
    }
    if meta.len() > MAX_BSP_INPUT_BYTES {
        return Err(ModkitError::Content(format!(
            "'{}' is {} bytes, exceeding the {MAX_BSP_INPUT_BYTES}-byte limit",
            bsp_path.display(),
            meta.len()
        )));
    }
    let raw_bytes = fs::read(bsp_path).map_err(io_err(bsp_path))?;
    let mesh = bake_bsp_navmesh_bytes(&raw_bytes, config)
        .map_err(|err| ModkitError::Content(format!("bake '{}': {err}", bsp_path.display())))?;
    let encoded = mesh
        .encode()
        .map_err(|err| ModkitError::Content(format!("encode navmesh: {err}")))?;
    let decoded = EgwNavMesh::decode(&encoded)
        .map_err(|err| ModkitError::Content(format!("validate encoded navmesh: {err}")))?;

    let target_out = match out_path {
        Some(p) => p.to_owned(),
        None => bsp_path.with_extension("egwnav"),
    };
    write_navmesh_bytes(&target_out, &encoded)?;

    let map_name = bsp_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let stats = NavMeshStats::from_mesh(&decoded);
    let report = NavBakeReport {
        out_path: target_out,
        map_name,
        tile_count: stats.tile_count,
        poly_count: stats.poly_count,
        link_count: stats.link_count,
        cross_tile_link_count: stats.cross_tile_link_count,
        offmesh_link_count: stats.offmesh_link_count,
        byte_size: encoded.len(),
    };
    Ok((report, stats))
}

fn write_navmesh_bytes(out_path: &Path, bytes: &[u8]) -> Result<(), ModkitError> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    fs::write(out_path, bytes).map_err(io_err(out_path))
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
