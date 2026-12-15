//! Top-level `[world]` validation: metadata, sun, command map, bounds, and water volumes.

use std::collections::BTreeMap;
use std::path::Path;

use etgold_bsp::EGW_HARD_COORD_BOUND;

use super::entities::{
    validate_world_instances, validate_world_scatter, validate_world_territories,
    validate_world_vehicles,
};
use super::terrain::{
    validate_world_grass, validate_world_heightmap, validate_world_materials, validate_world_tiles,
};
use super::{check_bounds2, check_pk3_path, has_extension_ci, is_relative_inside, is_valid_coord};
use crate::ModkitError;
use crate::manifest::schema::{
    MAX_WORLD_BOUNDS_RETURN_TIMEOUT_SECS, WorldBoundsConfig, WorldSpec, WorldSunSpec,
};

/// Maximum length of a `[world]` map stem (keeps `maps/<stem>/tile_255.ehf` under `MAX_QPATH`).
const MAX_WORLD_MAP_STEM_LEN: usize = 48;
/// Maximum length of `[world]` `title` (`longname` in `.arena`).
const MAX_WORLD_TITLE_LEN: usize = 128;
/// Maximum length of `[world]` `description` (`briefing` in `.arena`).
const MAX_WORLD_DESCRIPTION_LEN: usize = 2048;

fn check_stock_pattern(pattern: &str) -> Result<(), String> {
    let stripped = pattern.strip_suffix('/').unwrap_or(pattern);
    check_pk3_path(stripped)
}

pub(super) fn validate_world(world: &WorldSpec) -> Result<(), String> {
    let map = &world.map;
    if map.is_empty()
        || map.len() > MAX_WORLD_MAP_STEM_LEN
        || !map
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "[world] map '{map}' must be 1-{MAX_WORLD_MAP_STEM_LEN} \
             ASCII letters, digits, '_' or '-'"
        ));
    }

    if let Some(path) = &world.scenario
        && (!is_relative_inside(path) || !has_extension_ci(path, "toml"))
    {
        return Err("[world] scenario must be a relative .toml path inside the pack".into());
    }
    if let Some(map_path) = &world.trenchbroom_map {
        if !is_relative_inside(map_path) {
            return Err(format!(
                "[world] trenchbroom_map '{}' must be a relative path inside the pack",
                map_path.display()
            ));
        }
        if !has_extension_ci(map_path, "map") {
            return Err(format!(
                "[world] trenchbroom_map '{}' must end in .map",
                map_path.display()
            ));
        }
    }

    validate_world_metadata(world)?;
    validate_world_sun(&world.sun)?;
    validate_world_command_map(world)?;

    for (i, pattern) in world.allow_stock_paths.iter().enumerate() {
        check_stock_pattern(pattern)
            .map_err(|m| format!("[world] allow_stock_paths[{}]: {m}", i + 1))?;
    }

    for path in &world.allow_missing_collision {
        check_pk3_path(path).map_err(|m| format!("[world] allow_missing_collision: {m}"))?;
        if !has_extension_ci(Path::new(path), "glb") {
            return Err(format!(
                "[world] allow_missing_collision entry '{path}' must end in .glb"
            ));
        }
    }

    let mut proxy_targets = BTreeMap::new();
    for (target, proxy_path) in &world.collision_proxies {
        check_pk3_path(target)
            .map_err(|m| format!("[world.collision_proxies] target '{target}': {m}"))?;
        if let Some(prev) = proxy_targets.insert(target.to_ascii_lowercase(), target.as_str()) {
            return Err(format!(
                "[world.collision_proxies] duplicate target '{target}' conflicts with '{prev}' \
                 (VFS paths are case-insensitive)"
            ));
        }
        if !is_relative_inside(proxy_path) {
            return Err(format!(
                "[world.collision_proxies] proxy '{}' for '{target}' must be a relative path \
                 inside the pack",
                proxy_path.display()
            ));
        }
        if !has_extension_ci(proxy_path, "glb") {
            return Err(format!(
                "[world.collision_proxies] proxy '{}' for '{target}' must end in .glb",
                proxy_path.display()
            ));
        }
    }

    if world.heightmap.is_some() && !world.tiles.is_empty() {
        return Err("[world] cannot specify both [world.heightmap] and [[world.tiles]]".to_owned());
    }
    if let Some(hm) = &world.heightmap {
        validate_world_heightmap(hm)?;
    }
    validate_world_tiles(&world.tiles)?;
    if let Some(bounds) = &world.bounds {
        validate_world_bounds(world, bounds)?;
    }
    if let Some(skybox) = &world.skybox_3d {
        crate::skybox_3d::validate_skybox_3d(skybox, Path::new("pack.toml")).map_err(|err| {
            match err {
                ModkitError::Manifest { message, .. } => message,
                other => other.to_string(),
            }
        })?;
    }
    if !world.water.is_empty() {
        validate_world_water(world)?;
    }
    if let Some(cutout_path) = &world.cutout_mask {
        if !is_relative_inside(cutout_path) {
            return Err(format!(
                "[world] cutout_mask '{}' must be a relative path inside the pack",
                cutout_path.display()
            ));
        }
        if !has_extension_ci(cutout_path, "png") {
            return Err(format!(
                "[world] cutout_mask '{}' must end in .png",
                cutout_path.display()
            ));
        }
    }
    if let Some(road_path) = &world.road_mask {
        if !is_relative_inside(road_path) {
            return Err(format!(
                "[world] road_mask '{}' must be a relative path inside the pack",
                road_path.display()
            ));
        }
        if !has_extension_ci(road_path, "png") {
            return Err(format!(
                "[world] road_mask '{}' must end in .png",
                road_path.display()
            ));
        }
    }
    validate_world_materials(&world.materials)?;
    validate_world_instances(&world.instances)?;
    validate_world_scatter(&world.scatter)?;
    validate_world_grass(world)?;
    validate_world_territories(world)?;
    validate_world_vehicles(&world.vehicles)?;
    Ok(())
}

fn validate_world_metadata(world: &WorldSpec) -> Result<(), String> {
    if let Some(title) = &world.title {
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_WORLD_TITLE_LEN || trimmed.contains('\0') {
            return Err(format!(
                "[world] title must be 1-{MAX_WORLD_TITLE_LEN} non-NUL characters"
            ));
        }
    }
    if let Some(desc) = &world.description
        && (desc.len() > MAX_WORLD_DESCRIPTION_LEN || desc.contains('\0'))
    {
        return Err(format!(
            "[world] description must be at most {MAX_WORLD_DESCRIPTION_LEN} non-NUL characters"
        ));
    }
    for (i, gt) in world.gametypes.iter().enumerate() {
        if gt.is_empty()
            || !gt
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!(
                "[world] gametypes[{}] '{gt}' must be non-empty ASCII letters, digits, '_' or '-'",
                i + 1
            ));
        }
    }
    for (field, value) in [
        ("axis_respawntime", world.axis_respawntime),
        ("allied_respawntime", world.allied_respawntime),
        ("timelimit", world.timelimit),
    ] {
        if value == Some(0) {
            return Err(format!("[world] {field} must be greater than 0"));
        }
    }
    if let Some(path) = &world.levelshot {
        if !is_relative_inside(path) {
            return Err(format!(
                "[world] levelshot '{}' must be a relative path inside the pack",
                path.display()
            ));
        }
        let valid_ext = ["tga", "jpg", "jpeg", "png"]
            .iter()
            .any(|ext| has_extension_ci(path, ext));
        if !valid_ext {
            return Err(format!(
                "[world] levelshot '{}' must end in .tga, .jpg, .jpeg, or .png",
                path.display()
            ));
        }
    }
    Ok(())
}

fn validate_world_sun(sun: &WorldSunSpec) -> Result<(), String> {
    if let Some(direction) = sun.direction {
        if !direction.iter().all(|v| v.is_finite()) {
            return Err("[world.sun] direction must be finite".to_owned());
        }
        let len_sq =
            direction[0] * direction[0] + direction[1] * direction[1] + direction[2] * direction[2];
        if len_sq <= 1e-12 {
            return Err("[world.sun] direction must be non-zero".to_owned());
        }
    }
    if let Some(color) = sun.color
        && !color.iter().all(|v| v.is_finite())
    {
        return Err("[world.sun] color must be finite".to_owned());
    }
    if let Some(ambient) = sun.ambient
        && !ambient.iter().all(|v| v.is_finite())
    {
        return Err("[world.sun] ambient must be finite".to_owned());
    }
    if let Some(intensity) = sun.intensity
        && (!intensity.is_finite() || intensity < 0.0)
    {
        return Err(format!(
            "[world.sun] intensity must be finite and non-negative, got {intensity}"
        ));
    }
    Ok(())
}

fn validate_world_command_map(world: &WorldSpec) -> Result<(), String> {
    match (
        &world.command_map,
        world.command_map_mins,
        world.command_map_maxs,
    ) {
        (Some(path), mins, maxs) if path.eq_ignore_ascii_case("auto") => match (mins, maxs) {
            (Some(lo), Some(hi)) => check_bounds2("[world] command_map", lo, hi)?,
            (None, None) => {}
            _ => {
                return Err(
                    "[world] command_map_mins and command_map_maxs must both be set".to_owned(),
                );
            }
        },
        (Some(path), Some(mins), Some(maxs)) => {
            check_pk3_path(path).map_err(|m| format!("[world] command_map: {m}"))?;
            check_bounds2("[world] command_map", mins, maxs)?;
        }
        (Some(_), _, _) => {
            return Err(
                "[world] command_map requires command_map_mins and command_map_maxs".to_owned(),
            );
        }
        (None, None, None) => {}
        (None, _, _) => {
            return Err(
                "[world] command_map_mins/maxs cannot be set without command_map".to_owned(),
            );
        }
    }
    Ok(())
}

fn validate_world_bounds(world: &WorldSpec, bounds: &WorldBoundsConfig) -> Result<(), String> {
    let at = |msg: String| format!("[world.bounds] {msg}");
    if !bounds.inset.is_finite() || bounds.inset < 0.0 || bounds.inset > EGW_HARD_COORD_BOUND {
        return Err(at(format!(
            "inset must be finite and in 0.0..={EGW_HARD_COORD_BOUND}, got {}",
            bounds.inset
        )));
    }
    if !bounds.return_timeout_secs.is_finite()
        || bounds.return_timeout_secs <= 0.0
        || bounds.return_timeout_secs > MAX_WORLD_BOUNDS_RETURN_TIMEOUT_SECS
    {
        return Err(at(format!(
            "return_timeout_secs must be finite and in (0.0, \
             {MAX_WORLD_BOUNDS_RETURN_TIMEOUT_SECS}], got {}",
            bounds.return_timeout_secs
        )));
    }

    let resolved_xy = match (bounds.mins_xy, bounds.maxs_xy) {
        (Some(mins), Some(maxs)) => {
            check_bounds2("[world.bounds]", mins, maxs)?;
            Some((mins, maxs))
        }
        (None, None) => {
            if let Some(hm) = &world.heightmap {
                let (_, world_size) = hm.resolved_sizes();
                Some((
                    hm.origin_xy,
                    [hm.origin_xy[0] + world_size, hm.origin_xy[1] + world_size],
                ))
            } else if !world.tiles.is_empty() {
                let mut mins = [f32::INFINITY; 2];
                let mut maxs = [f32::NEG_INFINITY; 2];
                for tile in &world.tiles {
                    mins[0] = mins[0].min(tile.origin_xy[0]);
                    mins[1] = mins[1].min(tile.origin_xy[1]);
                    maxs[0] = maxs[0].max(tile.origin_xy[0] + tile.tile_size);
                    maxs[1] = maxs[1].max(tile.origin_xy[1] + tile.tile_size);
                }
                Some((mins, maxs))
            } else {
                None
            }
        }
        _ => {
            return Err(at("mins_xy and maxs_xy must both be set".to_owned()));
        }
    };

    if let Some((mins, maxs)) = resolved_xy {
        for axis in 0..2 {
            let play_min = mins[axis] + bounds.inset;
            let play_max = maxs[axis] - bounds.inset;
            if play_min >= play_max {
                return Err(at(format!(
                    "inset ({}) collapses playable extent on axis {axis}: \
                     [{}, {}] -> [{play_min}, {play_max}]",
                    bounds.inset, mins[axis], maxs[axis]
                )));
            }
        }
    }

    if let Some(min_z) = bounds.wall_height_min
        && !is_valid_coord(min_z)
    {
        return Err(at(format!(
            "wall_height_min ({min_z}) must be finite and within ±{EGW_HARD_COORD_BOUND}"
        )));
    }
    if let Some(max_z) = bounds.wall_height_max
        && !is_valid_coord(max_z)
    {
        return Err(at(format!(
            "wall_height_max ({max_z}) must be finite and within ±{EGW_HARD_COORD_BOUND}"
        )));
    }
    if let (Some(min_z), Some(max_z)) = (bounds.wall_height_min, bounds.wall_height_max)
        && min_z >= max_z
    {
        return Err(at(format!(
            "wall_height_min ({min_z}) must be strictly less than wall_height_max ({max_z})"
        )));
    }

    Ok(())
}

fn validate_world_water(world: &WorldSpec) -> Result<(), String> {
    if world.water.len() > crate::water::MAX_WATER_VOLUMES {
        return Err(format!(
            "[[world.water]] count {} exceeds limit ({})",
            world.water.len(),
            crate::water::MAX_WATER_VOLUMES
        ));
    }
    let default_bounds_xy = if let Some(hm) = &world.heightmap {
        let (_, world_size) = hm.resolved_sizes();
        (
            hm.origin_xy,
            [hm.origin_xy[0] + world_size, hm.origin_xy[1] + world_size],
        )
    } else if !world.tiles.is_empty() {
        let mut mins = [f32::INFINITY; 2];
        let mut maxs = [f32::NEG_INFINITY; 2];
        for tile in &world.tiles {
            mins[0] = mins[0].min(tile.origin_xy[0]);
            mins[1] = mins[1].min(tile.origin_xy[1]);
            maxs[0] = maxs[0].max(tile.origin_xy[0] + tile.tile_size);
            maxs[1] = maxs[1].max(tile.origin_xy[1] + tile.tile_size);
        }
        (mins, maxs)
    } else {
        ([-1024.0, -1024.0], [1024.0, 1024.0])
    };
    for cfg in &world.water {
        cfg.validate(default_bounds_xy)?;
    }
    Ok(())
}
