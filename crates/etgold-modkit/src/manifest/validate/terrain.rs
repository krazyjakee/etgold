//! Validation of `[world.heightmap]`, `[[world.tiles]]`, `[[world.materials]]`, and
//! `[[world.grass]]`.

use std::collections::BTreeSet;

use etgold_bsp::{EGW_HARD_COORD_BOUND, MAX_EGW_TILE_RESOLUTION, MAX_EGW_TILES};

use super::{
    check_bounds2, check_pk3_path, has_extension_ci, is_heightmap_ext, is_raster_image_ext,
    is_relative_inside, is_valid_coord,
};
use crate::manifest::schema::{WorldHeightmapSpec, WorldMaterialSpec, WorldSpec, WorldTileSpec};

/// Matches `etgold-bsp`'s internal material cap.
const MAX_WORLD_MATERIALS: usize = 8192;
/// Matches `etgold-bsp`'s internal per-tile material layer cap.
const MAX_WORLD_MATERIAL_LAYERS_PER_TILE: usize = 16;

/// `[[world.grass]]`: value ranges (shared with the `.egw` validator) and `material_weights`
/// names that must exist among the world's terrain materials.
pub(super) fn validate_world_grass(world: &WorldSpec) -> Result<(), String> {
    if world.grass.len() > etgold_bsp::MAX_EGW_GRASS_LAYERS {
        return Err(format!(
            "[[world.grass]] count {} exceeds limit ({})",
            world.grass.len(),
            etgold_bsp::MAX_EGW_GRASS_LAYERS
        ));
    }
    let known: BTreeSet<&str> = world
        .materials
        .iter()
        .map(|m| m.name.as_str())
        .chain(
            world
                .heightmap
                .iter()
                .flat_map(|hm| hm.material_layers.iter().map(String::as_str)),
        )
        .chain(
            world
                .tiles
                .iter()
                .flat_map(|t| t.material_layers.iter().map(String::as_str)),
        )
        .collect();
    for (i, spec) in world.grass.iter().enumerate() {
        let at = |msg: String| format!("[[world.grass]] #{} ({}): {msg}", i + 1, spec.name);
        spec.to_egw_layer()
            .validate(i)
            .map_err(|e| at(e.to_string()))?;
        if known.is_empty() {
            continue;
        }
        for name in spec.material_weights.keys() {
            if !known.contains(name.as_str()) {
                let list = known.iter().copied().collect::<Vec<_>>().join(", ");
                return Err(at(format!(
                    "material_weights names unknown terrain material '{name}' (known: {list})"
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_world_heightmap(hm: &WorldHeightmapSpec) -> Result<(), String> {
    let at = |msg: String| format!("[world.heightmap] {msg}");
    if !is_relative_inside(&hm.image) {
        return Err(at(format!(
            "image '{}' must be a relative path inside the pack",
            hm.image.display()
        )));
    }
    if !is_heightmap_ext(&hm.image) {
        return Err(at(format!(
            "image '{}' must end in .png or .r16",
            hm.image.display()
        )));
    }
    if hm.tiles_per_side == 0 {
        return Err(at("tiles_per_side must be at least 1".to_owned()));
    }
    let total_tiles = (hm.tiles_per_side as usize)
        .checked_mul(hm.tiles_per_side as usize)
        .ok_or_else(|| at("tiles_per_side overflow".to_owned()))?;
    if total_tiles > MAX_EGW_TILES {
        return Err(at(format!(
            "tiles_per_side {} yields {total_tiles} tiles, exceeding MAX_EGW_TILES \
             ({MAX_EGW_TILES})",
            hm.tiles_per_side
        )));
    }
    match (hm.world_size, hm.tile_size) {
        (Some(ws), None) => {
            if !ws.is_finite() || ws <= 0.0 {
                return Err(at(format!(
                    "world_size must be finite and positive, got {ws}"
                )));
            }
        }
        (None, Some(ts)) => {
            if !ts.is_finite() || ts <= 0.0 {
                return Err(at(format!(
                    "tile_size must be finite and positive, got {ts}"
                )));
            }
        }
        (Some(_), Some(_)) => {
            return Err(at("cannot specify both world_size and tile_size".to_owned()));
        }
        (None, None) => {
            return Err(at("must specify either world_size or tile_size".to_owned()));
        }
    }
    let (_, world_size) = hm.resolved_sizes();
    let max_xy = [hm.origin_xy[0] + world_size, hm.origin_xy[1] + world_size];
    check_bounds2("bounds", hm.origin_xy, max_xy).map_err(&at)?;

    if !is_valid_coord(hm.min_z) || !is_valid_coord(hm.max_z) {
        return Err(at(format!(
            "elevation bounds [{}, {}] must be finite and within ±{EGW_HARD_COORD_BOUND}",
            hm.min_z, hm.max_z
        )));
    }
    if hm.min_z >= hm.max_z {
        return Err(at(format!(
            "min_z ({}) must be strictly less than max_z ({})",
            hm.min_z, hm.max_z
        )));
    }
    if let Some(res) = hm.tile_resolution {
        check_tile_resolution(res).map_err(&at)?;
    }
    if let Some(splat) = &hm.splat_image {
        if !is_relative_inside(splat) {
            return Err(at(format!(
                "splat_image '{}' must be a relative path inside the pack",
                splat.display()
            )));
        }
        if !is_raster_image_ext(splat) {
            return Err(at(format!(
                "splat_image '{}' must end in .png, .tga, .jpg, or .jpeg",
                splat.display()
            )));
        }
    }
    if hm.material_layers.len() > MAX_WORLD_MATERIAL_LAYERS_PER_TILE {
        return Err(at(format!(
            "material_layers count {} exceeds limit ({MAX_WORLD_MATERIAL_LAYERS_PER_TILE})",
            hm.material_layers.len()
        )));
    }
    for (layer_idx, layer) in hm.material_layers.iter().enumerate() {
        if layer.trim().is_empty() {
            return Err(at(format!(
                "material_layers[{}] must not be empty",
                layer_idx + 1
            )));
        }
    }
    Ok(())
}

pub(super) fn validate_world_tiles(tiles: &[WorldTileSpec]) -> Result<(), String> {
    if tiles.len() > MAX_EGW_TILES {
        return Err(format!(
            "[world.tiles] count {} exceeds MAX_EGW_TILES ({MAX_EGW_TILES})",
            tiles.len()
        ));
    }
    for (i, tile) in tiles.iter().enumerate() {
        let at = |msg: String| format!("[[world.tiles]] #{}: {msg}", i + 1);
        if !tile.tile_size.is_finite() || tile.tile_size <= 0.0 {
            return Err(at(format!(
                "tile_size must be finite and positive, got {}",
                tile.tile_size
            )));
        }
        let max_xy = [
            tile.origin_xy[0] + tile.tile_size,
            tile.origin_xy[1] + tile.tile_size,
        ];
        check_bounds2("bounds", tile.origin_xy, max_xy).map_err(&at)?;

        for (j, prev) in tiles[..i].iter().enumerate() {
            let b_min = prev.origin_xy;
            let b_max = [b_min[0] + prev.tile_size, b_min[1] + prev.tile_size];
            if tile.origin_xy[0] < b_max[0]
                && b_min[0] < max_xy[0]
                && tile.origin_xy[1] < b_max[1]
                && b_min[1] < max_xy[1]
            {
                return Err(at(format!("overlaps tile #{}", j + 1)));
            }
        }

        let source_count = usize::from(tile.height_file.is_some())
            + usize::from(tile.heightmap.is_some())
            + usize::from(tile.flat_height.is_some())
            + usize::from(tile.samples.is_some());
        if source_count != 1 {
            return Err(at(
                "must specify exactly one of height_file, heightmap, flat_height, or samples"
                    .to_owned(),
            ));
        }

        if let Some(path) = &tile.height_file {
            if !is_relative_inside(path) {
                return Err(at(format!(
                    "height_file '{}' must be a relative path inside the pack",
                    path.display()
                )));
            }
            if !has_extension_ci(path, "ehf") {
                return Err(at(format!(
                    "height_file '{}' must end in .ehf",
                    path.display()
                )));
            }
            if let Some(res) = tile.resolution {
                check_tile_resolution(res).map_err(&at)?;
            }
            if let Some(min_z) = tile.min_z
                && !is_valid_coord(min_z)
            {
                return Err(at(format!("min_z {min_z} exceeds ±{EGW_HARD_COORD_BOUND}")));
            }
            if let Some(max_z) = tile.max_z
                && !is_valid_coord(max_z)
            {
                return Err(at(format!("max_z {max_z} exceeds ±{EGW_HARD_COORD_BOUND}")));
            }
            if let (Some(min_z), Some(max_z)) = (tile.min_z, tile.max_z)
                && min_z > max_z
            {
                return Err(at(format!("inverted elevation bounds [{min_z}, {max_z}]")));
            }
        } else if let Some(path) = &tile.heightmap {
            if !is_relative_inside(path) {
                return Err(at(format!(
                    "heightmap '{}' must be a relative path inside the pack",
                    path.display()
                )));
            }
            if !is_heightmap_ext(path) {
                return Err(at(format!(
                    "heightmap '{}' must end in .png or .r16",
                    path.display()
                )));
            }
            if let Some(res) = tile.resolution {
                check_tile_resolution(res).map_err(&at)?;
            }
            let min_z = tile
                .min_z
                .ok_or_else(|| at("heightmap requires min_z".to_owned()))?;
            let max_z = tile
                .max_z
                .ok_or_else(|| at("heightmap requires max_z".to_owned()))?;
            if !is_valid_coord(min_z) || !is_valid_coord(max_z) {
                return Err(at(format!(
                    "elevation bounds [{min_z}, {max_z}] must be finite and within \
                     ±{EGW_HARD_COORD_BOUND}"
                )));
            }
            if min_z >= max_z {
                return Err(at(format!(
                    "heightmap min_z ({min_z}) must be strictly less than max_z ({max_z})"
                )));
            }
        } else if let Some(flat_z) = tile.flat_height {
            if !is_valid_coord(flat_z) {
                return Err(at(format!(
                    "flat_height {flat_z} must be finite and within ±{EGW_HARD_COORD_BOUND}"
                )));
            }
            let res = tile.resolution.unwrap_or(2);
            check_tile_resolution(res).map_err(&at)?;
            let min_z = tile.min_z.unwrap_or(flat_z);
            let max_z = tile.max_z.unwrap_or(flat_z);
            if !is_valid_coord(min_z) || !is_valid_coord(max_z) || min_z > flat_z || flat_z > max_z
            {
                return Err(at(format!(
                    "flat_height {flat_z} must lie within [{min_z}, {max_z}]"
                )));
            }
        } else if let Some(samples) = &tile.samples {
            let res = tile
                .resolution
                .ok_or_else(|| at("samples requires resolution".to_owned()))?;
            check_tile_resolution(res).map_err(&at)?;
            let min_z = tile
                .min_z
                .ok_or_else(|| at("samples requires min_z".to_owned()))?;
            let max_z = tile
                .max_z
                .ok_or_else(|| at("samples requires max_z".to_owned()))?;
            if !is_valid_coord(min_z) || !is_valid_coord(max_z) || min_z > max_z {
                return Err(at(format!(
                    "invalid elevation bounds [{min_z}, {max_z}] \
                     (must be within ±{EGW_HARD_COORD_BOUND})"
                )));
            }
            let expected = (res as usize)
                .checked_mul(res as usize)
                .ok_or_else(|| at("resolution sample count overflow".to_owned()))?;
            if samples.len() != expected {
                return Err(at(format!(
                    "expected {expected} samples for resolution {res}x{res}, got {}",
                    samples.len()
                )));
            }
        }

        if let Some(splat) = &tile.splat_path {
            check_pk3_path(splat).map_err(|m| at(format!("splat_path: {m}")))?;
        }
        if let Some(cutout_path) = &tile.cutout_mask {
            if !is_relative_inside(cutout_path) {
                return Err(at(format!(
                    "cutout_mask '{}' must be a relative path inside the pack",
                    cutout_path.display()
                )));
            }
            if !has_extension_ci(cutout_path, "png") && !has_extension_ci(cutout_path, "ecm1") {
                return Err(at(format!(
                    "cutout_mask '{}' must end in .png or .ecm1",
                    cutout_path.display()
                )));
            }
        }
        if tile.material_layers.len() > MAX_WORLD_MATERIAL_LAYERS_PER_TILE {
            return Err(at(format!(
                "material_layers count {} exceeds limit ({MAX_WORLD_MATERIAL_LAYERS_PER_TILE})",
                tile.material_layers.len()
            )));
        }
        for (layer_idx, layer) in tile.material_layers.iter().enumerate() {
            if layer.trim().is_empty() {
                return Err(at(format!(
                    "material_layers[{}] must not be empty",
                    layer_idx + 1
                )));
            }
        }
    }
    Ok(())
}

fn check_tile_resolution(res: u32) -> Result<(), String> {
    if res < 2 {
        return Err(format!("resolution {res} must be at least 2"));
    }
    if res > MAX_EGW_TILE_RESOLUTION {
        return Err(format!(
            "resolution {res} exceeds MAX_EGW_TILE_RESOLUTION ({MAX_EGW_TILE_RESOLUTION})"
        ));
    }
    Ok(())
}

pub(super) fn validate_world_materials(materials: &[WorldMaterialSpec]) -> Result<(), String> {
    if materials.len() > MAX_WORLD_MATERIALS {
        return Err(format!(
            "[world.materials] count {} exceeds limit ({MAX_WORLD_MATERIALS})",
            materials.len()
        ));
    }
    let mut seen_names = BTreeSet::new();
    for (i, mat) in materials.iter().enumerate() {
        let at = |msg: String| format!("[[world.materials]] #{} ({}): {msg}", i + 1, mat.name);
        if mat.name.trim().is_empty() {
            return Err(at("name must not be empty".to_owned()));
        }
        if !seen_names.insert(mat.name.trim().to_ascii_lowercase()) {
            return Err(at("duplicate material name".to_owned()));
        }
        check_pk3_path(&mat.fallback_path).map_err(|m| at(format!("fallback_path: {m}")))?;
        for (field, opt) in [
            ("ktx2_path", &mat.ktx2_path),
            ("normal_ktx2_path", &mat.normal_ktx2_path),
            ("normal_fallback_path", &mat.normal_fallback_path),
        ] {
            if let Some(path) = opt {
                check_pk3_path(path).map_err(|m| at(format!("{field}: {m}")))?;
            }
        }
        if let Some(size) = mat.uv_world_size {
            let range = etgold_bsp::egw::MIN_EGW_MATERIAL_UV_WORLD_SIZE
                ..=etgold_bsp::egw::MAX_EGW_MATERIAL_UV_WORLD_SIZE;
            if !range.contains(&size) {
                return Err(at(format!(
                    "uv_world_size {size} must be in [{}, {}] units",
                    range.start(),
                    range.end()
                )));
            }
        }
    }
    Ok(())
}
