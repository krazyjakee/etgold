use std::path::Path;

use etgold_bsp::egw::{EgwHeightfieldCutoutMask, EgwProbeGrid, EgwSkybox3d};
use etgold_bsp::{
    BspEntity, EGW_HARD_COORD_BOUND, EGW_SURFACE_FORMAT_VERSION, EgwCommandMap, EgwHeightfieldTile,
    EgwSurfaceTable,
};

use super::validate::{MAX_WORLD_SOURCE_BYTES, decode_bounded_image};
use crate::command_map::heightfield_bounds_xy;
use crate::init_world::title_case_stem;
use crate::manifest::WorldSpec;
use crate::terrain_import::read_bounded_file;
use crate::world::{CompiledWorld, HeightfieldTileInput, WorldspawnMetadata};
use crate::{Contents, MANIFEST_FILE, ModkitError};

pub(super) enum CommandMapMode {
    Explicit(Option<EgwCommandMap>),
    Auto {
        vfs_path: String,
        bounds_xy: ([f32; 2], [f32; 2]),
    },
}

fn escape_arena_value(raw: &str, allow_newlines: bool) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        match ch {
            '"' => out.push('\''),
            '\n' if allow_newlines => out.push_str("\\n"),
            '\n' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.trim().to_owned()
}

/// Generates a W:ET / ET:Legacy `scripts/<map>.arena` file from `[world]` and `worldspawn` data.
#[must_use]
pub(crate) fn generate_arena_script(world: &WorldSpec, ws_meta: &WorldspawnMetadata) -> String {
    let raw_title = world
        .title
        .as_deref()
        .or(ws_meta.message.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| title_case_stem(&world.map));
    let title = escape_arena_value(&raw_title, false);
    let raw_desc = world
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("ETGold world map ({title})."));
    let briefing = escape_arena_value(&raw_desc, true);
    let gametypes = if world.gametypes.is_empty() {
        "wolfmp wolfsw wolflms".to_owned()
    } else {
        world.gametypes.join(" ")
    };
    let timelimit = world.timelimit.unwrap_or(20);
    let axis_respawn = world.axis_respawntime.unwrap_or(15);
    let allied_respawn = world.allied_respawntime.unwrap_or(15);
    format!(
        "{{\n\
         \tmap\t\t\"{}\"\n\
         \tlongname\t\"{title}\"\n\
         \ttype\t\t\"{gametypes}\"\n\
         \ttimelimit\t{timelimit}\n\
         \taxisRespawnTime\t{axis_respawn}\n\
         \talliedRespawnTime\t{allied_respawn}\n\
         \tbriefing\t\"{briefing}\"\n\
         \tmapposition_x\t500\n\
         \tmapposition_y\t500\n\
         }}\n",
        world.map
    )
}

pub(super) fn resolve_command_map_mode(
    world: &WorldSpec,
    ws_meta: &WorldspawnMetadata,
    heightfields: &[HeightfieldTileInput],
    contents: &Contents,
) -> Result<CommandMapMode, ModkitError> {
    let auto_path = format!("levelshots/{}_cc.tga", world.map);
    if let Some(cm) = &world.command_map {
        if cm.eq_ignore_ascii_case("auto") {
            let bounds_xy = match (world.command_map_mins, world.command_map_maxs) {
                (Some(lo), Some(hi)) => (lo, hi),
                _ => heightfield_bounds_xy(heightfields).ok_or_else(|| {
                    ModkitError::Content(
                        "[world] command_map = 'auto' requires at least one heightfield tile"
                            .to_owned(),
                    )
                })?,
            };
            return Ok(CommandMapMode::Auto {
                vfs_path: auto_path,
                bounds_xy,
            });
        }
        if let (Some(lo), Some(hi)) = (world.command_map_mins, world.command_map_maxs) {
            return Ok(CommandMapMode::Explicit(Some(EgwCommandMap {
                image_path: cm.clone(),
                world_mins_xy: lo,
                world_maxs_xy: hi,
            })));
        }
    }

    if let Some(ws_cm) = &ws_meta.egw_command_map {
        if ws_cm.eq_ignore_ascii_case("auto") {
            let bounds_xy = heightfield_bounds_xy(heightfields).ok_or_else(|| {
                ModkitError::Content(
                    "worldspawn.egw_command_map = 'auto' requires at least one heightfield tile"
                        .to_owned(),
                )
            })?;
            return Ok(CommandMapMode::Auto {
                vfs_path: auto_path,
                bounds_xy,
            });
        }
        return Ok(CommandMapMode::Explicit(
            heightfield_bounds_xy(heightfields).map(|(lo, hi)| EgwCommandMap {
                image_path: ws_cm.clone(),
                world_mins_xy: lo,
                world_maxs_xy: hi,
            }),
        ));
    }

    if let Some(bounds_xy) = heightfield_bounds_xy(heightfields) {
        if contents.contains_ci(&auto_path) {
            return Ok(CommandMapMode::Explicit(Some(EgwCommandMap {
                image_path: auto_path,
                world_mins_xy: bounds_xy.0,
                world_maxs_xy: bounds_xy.1,
            })));
        }
        return Ok(CommandMapMode::Auto {
            vfs_path: auto_path,
            bounds_xy,
        });
    }

    Ok(CommandMapMode::Explicit(None))
}

pub(super) fn apply_pack_water_volumes(
    world: &WorldSpec,
    heightfields: &[HeightfieldTileInput],
    compiled: &mut CompiledWorld,
) -> Result<bool, ModkitError> {
    if world.water.is_empty() {
        return Ok(false);
    }

    let world_bounds_xy = heightfield_bounds_xy(heightfields).unwrap_or((
        [
            compiled.manifest.world_mins[0],
            compiled.manifest.world_mins[1],
        ],
        [
            compiled.manifest.world_maxs[0],
            compiled.manifest.world_maxs[1],
        ],
    ));
    let water_out = crate::water::compile_water_volumes(&world.water, world_bounds_xy)
        .map_err(ModkitError::Content)?;

    let surf_path = EgwSurfaceTable::vfs_path(&world.map);
    let existing_idx = compiled
        .extra_files
        .iter()
        .position(|(path, _)| path.eq_ignore_ascii_case(&surf_path));
    let mut surface_table = if let Some(idx) = existing_idx {
        let text = std::str::from_utf8(&compiled.extra_files[idx].1)
            .map_err(|e| ModkitError::Content(format!("invalid UTF-8 in '{surf_path}': {e}")))?;
        EgwSurfaceTable::parse(text)
            .map_err(|e| ModkitError::Content(format!("invalid '{surf_path}': {e}")))?
    } else {
        EgwSurfaceTable {
            version: EGW_SURFACE_FORMAT_VERSION,
            faces: Vec::new(),
            inline_faces: Vec::new(),
        }
    };

    water_out
        .append_to_manifest_and_surfaces(
            &mut compiled.manifest.collision_brushes,
            &mut surface_table.faces,
        )
        .map_err(ModkitError::Content)?;

    for brush in &water_out.collision_brushes {
        for axis in 0..3 {
            compiled.manifest.world_mins[axis] = compiled.manifest.world_mins[axis]
                .min(brush.mins[axis])
                .max(-EGW_HARD_COORD_BOUND);
            compiled.manifest.world_maxs[axis] = compiled.manifest.world_maxs[axis]
                .max(brush.maxs[axis])
                .min(EGW_HARD_COORD_BOUND);
        }
    }

    if let Some(fog_vars) = water_out.worldspawn_waterfogvars() {
        compiled.manifest.entity_string = crate::water::inject_worldspawn_waterfogvars(
            &compiled.manifest.entity_string,
            &fog_vars,
        );
    }

    if !surface_table.is_empty() {
        let text = surface_table
            .to_toml_string()
            .map_err(|e| ModkitError::Content(format!("serialize '{surf_path}': {e}")))?;
        EgwSurfaceTable::parse(&text)
            .map_err(|e| ModkitError::Content(format!("validate '{surf_path}': {e}")))?;
        if let Some(idx) = existing_idx {
            compiled.extra_files[idx].1 = text.into_bytes();
        } else {
            compiled.extra_files.push((surf_path, text.into_bytes()));
        }
    }

    Ok(true)
}

pub(super) fn package_pack_skybox_3d(
    pack_dir: &Path,
    world: &WorldSpec,
    parsed_entities: &[BspEntity],
    contents: &mut Contents,
) -> Result<(), ModkitError> {
    let manifest_path = pack_dir.join(MANIFEST_FILE);
    let Some(skybox) = crate::skybox_3d::merge_skybox_3d_with_entity(
        world.skybox_3d.as_ref(),
        parsed_entities,
        &manifest_path,
    )?
    else {
        return Ok(());
    };

    if !skybox.model.trim().is_empty() {
        let pkg = crate::skybox_3d::validate_vista_glb_package(pack_dir, &skybox)?;
        if !contents.contains_ci(&pkg.vfs_model_path) {
            contents.add_file(pkg.vfs_model_path, pkg.source_path, "3D skybox vista model")?;
        }
    }

    skybox
        .validate()
        .map_err(|e| ModkitError::Content(format!("invalid 3D skybox companion: {e}")))?;
    let toml_text = skybox
        .to_toml_string()
        .map_err(|e| ModkitError::Content(format!("serialize 3D skybox companion: {e}")))?;
    EgwSkybox3d::parse(&toml_text)
        .map_err(|e| ModkitError::Content(format!("validate 3D skybox companion: {e}")))?;
    contents.add(
        EgwSkybox3d::vfs_path(&world.map),
        toml_text.into_bytes(),
        "3D skybox vista companion",
    )?;
    Ok(())
}

pub(super) fn bake_pack_probes(
    world: &WorldSpec,
    parsed_entities: &[BspEntity],
    compiled: &mut CompiledWorld,
    contents: &mut Contents,
) -> Result<bool, ModkitError> {
    let has_interior_markers =
        crate::probes::extract_interior_probe_bounds(parsed_entities).is_some();
    let has_lights = !crate::probes::extract_point_lights(parsed_entities).is_empty();
    let brush_count = compiled.manifest.collision_brushes.len()
        + compiled
            .manifest
            .inline_models
            .iter()
            .map(|m| m.brushes.len())
            .sum::<usize>();
    if !has_interior_markers && !has_lights && brush_count == 0 {
        return Ok(false);
    }

    let max_cells = if has_interior_markers || has_lights {
        48_000
    } else if brush_count > 256 {
        2_048
    } else {
        4_096
    };
    let probe_path = EgwProbeGrid::vfs_path(&world.map);
    let config = crate::probes::ProbeBakeConfig {
        max_cells,
        probe_data_path: Some(probe_path.clone()),
        ..crate::probes::ProbeBakeConfig::default()
    };

    let (grid, volume) =
        crate::probes::bake_probe_grid(&compiled.manifest, parsed_entities, &config)
            .map_err(|e| ModkitError::Content(format!("bake interior lighting probes: {e}")))?;
    let epv_bytes = grid
        .encode_epv1()
        .map_err(|e| ModkitError::Content(format!("encode EPV1 probes: {e}")))?;
    EgwProbeGrid::decode_epv1(&epv_bytes)
        .map_err(|e| ModkitError::Content(format!("validate EPV1 probes: {e}")))?;
    compiled.manifest.probe_volume = Some(volume);
    contents.add(probe_path, epv_bytes, "baked EPV1 interior lighting probes")?;
    Ok(true)
}

pub(super) fn package_pack_cutouts(
    pack_dir: &Path,
    world: &WorldSpec,
    parsed_entities: &[BspEntity],
    tiles: &[EgwHeightfieldTile],
    contents: &mut Contents,
) -> Result<Vec<Option<EgwHeightfieldCutoutMask>>, ModkitError> {
    if tiles.is_empty() {
        return Ok(Vec::new());
    }
    let tb_cutouts = crate::cutout::extract_cutout_volumes(parsed_entities);
    let has_tile_cutouts = world.tiles.iter().any(|t| t.cutout_mask.is_some());
    if tb_cutouts.is_empty() && world.cutout_mask.is_none() && !has_tile_cutouts {
        return Ok(vec![None; tiles.len()]);
    }
    let mut tile_cutouts = Vec::with_capacity(tiles.len());

    let world_gray = if let Some(rel) = &world.cutout_mask {
        let full = pack_dir.join(rel);
        let bytes = read_bounded_file(&full, MAX_WORLD_SOURCE_BYTES)?;
        let rgba = decode_bounded_image(&bytes, &full)?;
        let gray = image::DynamicImage::ImageRgba8(rgba).into_luma8();
        let mut mins_xy = [f32::INFINITY; 2];
        let mut maxs_xy = [f32::NEG_INFINITY; 2];
        for tile in tiles {
            mins_xy[0] = mins_xy[0].min(tile.origin_xy[0]);
            mins_xy[1] = mins_xy[1].min(tile.origin_xy[1]);
            maxs_xy[0] = maxs_xy[0].max(tile.origin_xy[0] + tile.tile_size);
            maxs_xy[1] = maxs_xy[1].max(tile.origin_xy[1] + tile.tile_size);
        }
        Some((gray, mins_xy, maxs_xy))
    } else {
        None
    };

    for (idx, tile) in tiles.iter().enumerate() {
        let mut mask = crate::cutout::cutout_mask_for_tile(tile)
            .map_err(|e| ModkitError::Content(format!("tile {idx} cutout mask: {e}")))?;

        for vol in &tb_cutouts {
            crate::cutout::stamp_world_aabb(&mut mask, tile, vol.mins, vol.maxs);
        }

        if let Some((gray, mins_xy, maxs_xy)) = &world_gray {
            let world_mask =
                crate::cutout::cutout_mask_from_world_luma8_region(gray, tile, *mins_xy, *maxs_xy)
                    .map_err(|e| {
                        ModkitError::Content(format!("tile {idx} world cutout mask: {e}"))
                    })?;
            crate::cutout::union_cutout_masks(&mut mask, &world_mask)
                .map_err(|e| ModkitError::Content(format!("tile {idx} cutout union: {e}")))?;
        }

        if let Some(rel) = world.tiles.get(idx).and_then(|t| t.cutout_mask.as_ref()) {
            let full = pack_dir.join(rel);
            let bytes = read_bounded_file(&full, MAX_WORLD_SOURCE_BYTES)?;
            let is_ecm1 = rel
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ecm1"));
            let tile_mask = if is_ecm1 {
                EgwHeightfieldCutoutMask::decode_ecm1(&bytes)
                    .map_err(|e| crate::cutout::CutoutError::InvalidPayload(e.to_string()))
            } else {
                crate::cutout::cutout_mask_from_png_bytes(
                    &bytes,
                    tile.resolution - 1,
                    tile.resolution - 1,
                )
            }
            .map_err(|e| {
                ModkitError::Content(format!("tile {idx} cutout_mask '{}': {e}", rel.display()))
            })?;
            crate::cutout::union_cutout_masks(&mut mask, &tile_mask)
                .map_err(|e| ModkitError::Content(format!("tile {idx} cutout union: {e}")))?;
        }

        if !mask.is_empty() {
            let ecm_bytes = mask.encode_ecm1();
            EgwHeightfieldCutoutMask::decode_ecm1(&ecm_bytes).map_err(|e| {
                ModkitError::Content(format!("validate tile {idx} ECM1 cutout: {e}"))
            })?;
            let vfs_path = EgwHeightfieldCutoutMask::vfs_path_for_tile(&tile.height_path);
            contents.add(vfs_path, ecm_bytes, "heightfield ECM1 cutout mask")?;
            tile_cutouts.push(Some(mask));
        } else {
            tile_cutouts.push(None);
        }
    }

    Ok(tile_cutouts)
}
