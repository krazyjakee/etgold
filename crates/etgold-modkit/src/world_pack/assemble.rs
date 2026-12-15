use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use etgold_bsp::{
    EgwCommandMap, EgwHeightfieldTileData, EgwInstance, EgwLodEntry, EgwMaterialRef, EgwSunLight,
    EgwTerritoryRegion, MAX_EGW_INSTANCES,
};

use super::features::{
    CommandMapMode, apply_pack_water_volumes, bake_pack_probes, generate_arena_script,
    package_pack_cutouts, package_pack_skybox_3d, resolve_command_map_mode,
};
use super::validate::{
    MAX_WORLD_SOURCE_BYTES, check_packaged_or_stock, decode_bounded_image,
    is_excluded_world_src_ext, src_vfs_lower, validate_custom_vehicle_assets,
    validate_entity_and_audio_refs, validate_world_asset_refs, warn_unknown_vehicle_spawns,
};
use crate::command_map::{DEFAULT_COMMAND_MAP_SIZE, generate_command_map_tga};
use crate::manifest::{
    DEFAULT_WORLD_LOD1_DISTANCE, Manifest, WorldGrassSpec, WorldInstanceSpec, WorldSpec,
    clean_pack_path, is_allowed_stock_path,
};
use crate::scatter::compile_world_scatter;
use crate::terrain_import::{load_world_terrain, read_bounded_file};
use crate::trenchbroom::{
    DEFAULT_PREVIEW_RESOLUTION, MAX_PREVIEW_RESOLUTION, TerrainPreviewTile,
    build_multi_tile_terrain_preview_glb,
};
use crate::world::{
    HeightfieldTileInput, MapInspection, WorldCompileInput, compile_world_with_territories,
    inspect_trenchbroom_map,
};
use crate::{
    Contents, MANIFEST_FILE, ModkitError, SOURCE_DIR, collect_files, compile_manifest_models,
    io_err,
};

fn to_egw_instance(inst: &WorldInstanceSpec) -> EgwInstance {
    let lod_models = if let Some(lod1) = &inst.lod1_model {
        vec![EgwLodEntry {
            max_distance: inst.lod1_distance.unwrap_or(DEFAULT_WORLD_LOD1_DISTANCE),
            model_path: lod1.clone(),
        }]
    } else {
        inst.lod_models
            .iter()
            .map(|lod| EgwLodEntry {
                max_distance: lod.max_distance,
                model_path: lod.model.clone(),
            })
            .collect()
    };
    EgwInstance {
        model_path: inst.model.clone(),
        origin: inst.origin,
        angles_deg: inst.angles_deg,
        scale: inst.scale,
        hlod_cluster: inst.hlod_cluster,
        gameplay_occluder: inst.gameplay_occluder,
        portal_area: inst.portal_area,
        lod_models,
    }
}

/// Compiles and assembles all `.pk3` entries for a `[world]` pack without writing to disk.
pub(crate) fn assemble_world_pack(
    pack_dir: &Path,
    manifest: &Manifest,
    world: &WorldSpec,
) -> Result<Contents, ModkitError> {
    let mut contents = Contents::default();
    compile_manifest_models(pack_dir, manifest, &mut contents)?;

    let trenchbroom_map = match &world.trenchbroom_map {
        Some(rel) => {
            let full = pack_dir.join(rel);
            let bytes = read_bounded_file(&full, MAX_WORLD_SOURCE_BYTES)?;
            let text = String::from_utf8(bytes).map_err(|e| {
                ModkitError::Content(format!("{} is not valid UTF-8: {e}", full.display()))
            })?;
            Some(text)
        }
        None => None,
    };

    let MapInspection {
        meta: ws_meta,
        scenario_zones,
        instances: map_instances,
        exclusions: mut scatter_exclusions,
    } = match &trenchbroom_map {
        Some(text) => inspect_trenchbroom_map(text).map_err(ModkitError::Content)?,
        None => MapInspection::default(),
    };
    if world.instances.len() + map_instances.len() > MAX_EGW_INSTANCES {
        return Err(ModkitError::Content(format!(
            "total instance count {} exceeds MAX_EGW_INSTANCES ({MAX_EGW_INSTANCES})",
            world.instances.len() + map_instances.len()
        )));
    }

    let src_root = pack_dir.join(SOURCE_DIR);
    let mut referenced_models = BTreeSet::new();
    for inst in &world.instances {
        referenced_models.insert(inst.model.to_ascii_lowercase());
        if let Some(lod1) = &inst.lod1_model {
            referenced_models.insert(lod1.to_ascii_lowercase());
        }
        for lod in &inst.lod_models {
            referenced_models.insert(lod.model.to_ascii_lowercase());
        }
    }
    for inst in &map_instances {
        referenced_models.insert(inst.model_path.to_ascii_lowercase());
        for lod in &inst.lod_models {
            referenced_models.insert(lod.model_path.to_ascii_lowercase());
        }
    }
    for rule in &world.scatter {
        for prop in &rule.props {
            referenced_models.insert(prop.model.to_ascii_lowercase());
            if let Some(lod1) = &prop.lod1_model {
                referenced_models.insert(lod1.to_ascii_lowercase());
            }
        }
    }

    let custom_vehicles =
        crate::vehicles::load_and_validate_vehicle_defs(pack_dir, &world.vehicles)?;
    for veh in &custom_vehicles {
        referenced_models.insert(veh.definition.render.model_lod0.to_ascii_lowercase());
        if let Some(lod1) = &veh.definition.render.model_lod1 {
            referenced_models.insert(lod1.to_ascii_lowercase());
        }
        if let Some(dmg) = &veh.definition.render.damaged_model {
            referenced_models.insert(dmg.to_ascii_lowercase());
        }
    }

    // Compile-time-only inputs are never copied verbatim even if stored under `src/`.
    let mut compile_only_paths = BTreeSet::new();
    for veh in &custom_vehicles {
        compile_only_paths.insert(veh.source_path.clone());
    }
    if let Some(path) = &world.scenario {
        compile_only_paths.insert(clean_pack_path(pack_dir, path));
    }
    if let Some(map_rel) = &world.trenchbroom_map {
        compile_only_paths.insert(clean_pack_path(pack_dir, map_rel));
    }
    if let Some(levelshot_rel) = &world.levelshot {
        compile_only_paths.insert(clean_pack_path(pack_dir, levelshot_rel));
    }
    if let Some(cutout_rel) = &world.cutout_mask {
        compile_only_paths.insert(clean_pack_path(pack_dir, cutout_rel));
    }
    if let Some(hm) = &world.heightmap {
        compile_only_paths.insert(clean_pack_path(pack_dir, &hm.image));
        if let Some(splat_rel) = &hm.splat_image {
            compile_only_paths.insert(clean_pack_path(pack_dir, splat_rel));
        }
    }
    for tile in &world.tiles {
        if let Some(hf_rel) = &tile.height_file {
            compile_only_paths.insert(clean_pack_path(pack_dir, hf_rel));
        }
        if let Some(hm_rel) = &tile.heightmap {
            compile_only_paths.insert(clean_pack_path(pack_dir, hm_rel));
        }
        if let Some(cutout_rel) = &tile.cutout_mask {
            compile_only_paths.insert(clean_pack_path(pack_dir, cutout_rel));
        }
    }
    for rule in &world.scatter {
        if let Some(mask_rel) = &rule.density_mask {
            compile_only_paths.insert(clean_pack_path(pack_dir, mask_rel));
        }
        if let Some(excl_rel) = &rule.exclusion_mask {
            compile_only_paths.insert(clean_pack_path(pack_dir, excl_rel));
        }
    }
    for proxy_rel in world.collision_proxies.values() {
        let full = clean_pack_path(pack_dir, proxy_rel);
        let used_as_runtime =
            src_vfs_lower(&full, &src_root).is_some_and(|vfs| referenced_models.contains(&vfs));
        if !used_as_runtime {
            compile_only_paths.insert(full);
        }
    }
    for model in &manifest.model {
        let full = clean_pack_path(pack_dir, &model.src);
        let used_as_runtime =
            src_vfs_lower(&full, &src_root).is_some_and(|vfs| referenced_models.contains(&vfs));
        if !used_as_runtime {
            compile_only_paths.insert(full);
        }
    }

    let mut src_disk_by_lower = BTreeMap::new();
    if src_root.is_dir() {
        let mut files = Vec::new();
        collect_files(&src_root, &mut files)?;
        files.sort();
        for path in files {
            let rel = path
                .strip_prefix(&src_root)
                .map_err(|_| ModkitError::Content(format!("{} escapes src/", path.display())))?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_str())
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    ModkitError::Content(format!("{} is not a UTF-8 path", path.display()))
                })?
                .join("/");
            let ext = rel
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase);
            if ext.as_deref().is_some_and(is_excluded_world_src_ext) {
                continue;
            }
            if compile_only_paths.contains(&path) {
                continue;
            }
            src_disk_by_lower.insert(rel_str.to_ascii_lowercase(), path.clone());
            let origin = path.display().to_string();
            contents.add_file(rel_str, path, &origin)?;
        }
    }

    let credits = pack_dir.join("CREDITS.md");
    if credits.is_file() {
        contents.add_file("CREDITS.md".to_owned(), credits, "pack CREDITS.md")?;
    }

    if world.include_vehicles {
        for bundle in crate::vehicles::build_all_vehicle_glbs().map_err(ModkitError::Content)? {
            contents.add(bundle.lod0_path, bundle.lod0_bytes, "bundled vehicle")?;
            contents.add(bundle.lod1_path, bundle.lod1_bytes, "bundled vehicle")?;
        }
        for (vfs_path, bytes) in crate::vehicles::builtin_vehicle_def_files() {
            if !custom_vehicles
                .iter()
                .any(|v| v.vfs_path.eq_ignore_ascii_case(vfs_path))
                && !contents.contains_ci(vfs_path)
            {
                contents.add(
                    vfs_path.to_owned(),
                    bytes.to_vec(),
                    "bundled vehicle definition",
                )?;
            }
        }
    }

    for veh in &custom_vehicles {
        let origin = format!("vehicle definition {}", veh.source_path.display());
        contents.add(veh.vfs_path.clone(), veh.raw_bytes.clone(), &origin)?;
    }

    if let Some(levelshot_rel) = &world.levelshot {
        let full = pack_dir.join(levelshot_rel);
        let bytes = read_bounded_file(&full, MAX_WORLD_SOURCE_BYTES)?;
        let rgba = decode_bounded_image(&bytes, &full)?;
        let tga = crate::texture::encode_tga(&rgba);
        contents.add(
            format!("levelshots/{}.tga", world.map),
            tga,
            "world levelshot",
        )?;
    }

    let mut loaded_terrain = load_world_terrain(pack_dir, world, true)?;
    for (splat_path, splat_bytes) in loaded_terrain.generated_splat_files {
        contents.add(splat_path, splat_bytes, "auto-sliced terrain splat")?;
    }

    validate_world_asset_refs(pack_dir, world, &ws_meta, &map_instances, &contents)?;
    validate_custom_vehicle_assets(pack_dir, world, &custom_vehicles, &contents)?;

    let mut model_sources = BTreeMap::new();
    for (target, proxy_rel) in &world.collision_proxies {
        let proxy_path = pack_dir.join(proxy_rel);
        let bytes = read_bounded_file(&proxy_path, MAX_WORLD_SOURCE_BYTES)?;
        crate::prop_collision::collision_hulls_from_glb(&bytes).map_err(|e| {
            ModkitError::Content(format!(
                "collision proxy '{}' for '{target}': {e}",
                proxy_rel.display()
            ))
        })?;
        model_sources.insert(target.clone(), bytes);
    }

    // Handle case-insensitive VFS matches on case-sensitive filesystems for `.glb` props.
    let all_model_paths = world
        .instances
        .iter()
        .map(|i| i.model.as_str())
        .chain(map_instances.iter().map(|i| i.model_path.as_str()))
        .chain(
            world
                .scatter
                .iter()
                .flat_map(|r| r.props.iter().map(|p| p.model.as_str())),
        );
    for model_path in all_model_paths {
        if !model_path.to_ascii_lowercase().ends_with(".glb")
            || model_sources.contains_key(model_path)
        {
            continue;
        }
        let lower = model_path.to_ascii_lowercase();
        if let Some(disk_path) = src_disk_by_lower.get(&lower)
            && src_root.join(model_path) != *disk_path
        {
            let bytes = read_bounded_file(disk_path, MAX_WORLD_SOURCE_BYTES)?;
            model_sources.insert(model_path.to_owned(), bytes);
        }
    }

    let cm_mode =
        resolve_command_map_mode(world, &ws_meta, &loaded_terrain.heightfields, &contents)?;
    let needs_decoded_splats = world.scatter.iter().any(|r| r.splat_channel.is_some())
        || matches!(cm_mode, CommandMapMode::Auto { .. });
    if needs_decoded_splats {
        for (hf, slot) in loaded_terrain
            .heightfields
            .iter()
            .zip(&mut loaded_terrain.decoded_splats)
        {
            if slot.is_some() {
                continue;
            }
            let Some(splat) = hf.splat_path.as_deref() else {
                continue;
            };
            let Some(disk) = src_disk_by_lower.get(&splat.to_ascii_lowercase()) else {
                continue;
            };
            if let Ok(bytes) = read_bounded_file(disk, MAX_WORLD_SOURCE_BYTES)
                && let Ok(img) = decode_bounded_image(&bytes, disk)
            {
                *slot = Some(img);
            }
        }
    }

    for inst in &world.instances {
        scatter_exclusions
            .points
            .push([inst.origin[0], inst.origin[1]]);
    }
    // Exclude the full rotated XY collision footprint of every manually placed `.glb` prop
    // (especially large enterable buildings like hospitals, HQs, and warehouses) so declarative
    // foliage scatter never spawns trees or bushes inside building interiors.
    {
        type XyBounds = ([f32; 2], [f32; 2]);
        let mut glb_xy_cache: BTreeMap<String, Option<XyBounds>> = BTreeMap::new();
        let all_placed: Vec<(&str, [f32; 3], f32, f32)> = map_instances
            .iter()
            .map(|i| (i.model_path.as_str(), i.origin, i.angles_deg[1], i.scale))
            .chain(
                world
                    .instances
                    .iter()
                    .map(|i| (i.model.as_str(), i.origin, i.angles_deg[1], i.scale)),
            )
            .collect();
        for (model_path, origin, yaw_deg, scale) in all_placed {
            if !model_path.to_ascii_lowercase().ends_with(".glb") {
                continue;
            }
            let key = model_path.to_ascii_lowercase();
            let bounds = *glb_xy_cache.entry(key.clone()).or_insert_with(|| {
                let bytes = if let Some(b) = model_sources.get(model_path) {
                    b.clone()
                } else {
                    let disk = src_disk_by_lower
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| src_root.join(model_path));
                    read_bounded_file(&disk, MAX_WORLD_SOURCE_BYTES).ok()?
                };
                let hulls = crate::prop_collision::collision_hulls_from_glb(&bytes).ok()?;
                let mut lo = [f32::INFINITY; 2];
                let mut hi = [f32::NEG_INFINITY; 2];
                for hull in &hulls {
                    for v in &hull.vertices {
                        lo[0] = lo[0].min(v.x);
                        lo[1] = lo[1].min(v.y);
                        hi[0] = hi[0].max(v.x);
                        hi[1] = hi[1].max(v.y);
                    }
                }
                (lo[0].is_finite() && hi[0].is_finite()).then_some((lo, hi))
            });
            if let Some((bmin, bmax)) = bounds {
                let (sin_y, cos_y) = yaw_deg.to_radians().sin_cos();
                let mut wlo = [f32::INFINITY; 2];
                let mut whi = [f32::NEG_INFINITY; 2];
                for &lx in &[bmin[0] * scale, bmax[0] * scale] {
                    for &ly in &[bmin[1] * scale, bmax[1] * scale] {
                        let wx = origin[0] + lx * cos_y - ly * sin_y;
                        let wy = origin[1] + lx * sin_y + ly * cos_y;
                        wlo[0] = wlo[0].min(wx);
                        wlo[1] = wlo[1].min(wy);
                        whi[0] = whi[0].max(wx);
                        whi[1] = whi[1].max(wy);
                    }
                }
                if wlo[0].is_finite() && whi[0].is_finite() {
                    scatter_exclusions.brush_aabbs.push((wlo, whi));
                }
            }
        }
    }
    let remaining_instances =
        MAX_EGW_INSTANCES.saturating_sub(world.instances.len() + map_instances.len());
    let scattered_instances = compile_world_scatter(
        pack_dir,
        world,
        &loaded_terrain.heightfields,
        &loaded_terrain.decoded_splats,
        &scatter_exclusions,
        remaining_instances,
    )?;

    let mut instances: Vec<EgwInstance> = world.instances.iter().map(to_egw_instance).collect();
    instances.extend(scattered_instances);
    let command_map = match &cm_mode {
        CommandMapMode::Explicit(opt) => opt.clone(),
        CommandMapMode::Auto {
            vfs_path,
            bounds_xy,
        } => Some(EgwCommandMap {
            image_path: vfs_path.clone(),
            world_mins_xy: bounds_xy.0,
            world_maxs_xy: bounds_xy.1,
        }),
    };
    let resolved_sun = world
        .sun
        .resolve(&ws_meta.apply_sun_defaults(&EgwSunLight::default()));
    let materials: Vec<EgwMaterialRef> = world
        .materials
        .iter()
        .map(|m| EgwMaterialRef {
            name: m.name.clone(),
            ktx2_path: m.ktx2_path.clone(),
            fallback_path: m.fallback_path.clone(),
            normal_ktx2_path: m.normal_ktx2_path.clone(),
            normal_fallback_path: m.normal_fallback_path.clone(),
            orm_ktx2_path: m.orm_ktx2_path.clone(),
            orm_fallback_path: m.orm_fallback_path.clone(),
            surface_flags: m.surface_flags,
            uv_world_size: m.uv_world_size,
        })
        .collect();
    let extra_territories: Vec<EgwTerritoryRegion> = world
        .territories
        .iter()
        .map(|t| EgwTerritoryRegion {
            id: t.id.trim().to_owned(),
            name: t.name.trim().to_owned(),
            mins: t.mins,
            maxs: t.maxs,
            is_hq_team: t
                .is_hq_team
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase()),
        })
        .collect();
    let extra_links: Vec<(String, String)> = world
        .territory_links
        .iter()
        .map(|[a, b]| (a.trim().to_owned(), b.trim().to_owned()))
        .collect();

    let model_search_dirs = if src_root.is_dir() {
        vec![src_root]
    } else {
        Vec::new()
    };

    let grass_layers: Vec<etgold_bsp::EgwGrassLayer> = world
        .grass
        .iter()
        .map(WorldGrassSpec::to_egw_layer)
        .collect();

    let input = WorldCompileInput {
        name: world.map.clone(),
        trenchbroom_map,
        heightfields: loaded_terrain.heightfields,
        instances,
        sun: resolved_sun,
        command_map,
        materials,
        grass_mask_path: world.grass_mask.clone(),
        grass_layers,
        generate_preview_glb: world.generate_preview_glb,
        model_sources,
        model_search_dirs,
    };

    let mut compiled =
        compile_world_with_territories(&input, &extra_territories, &extra_links, false)
            .map_err(ModkitError::Content)?;

    for (idx, prefab) in compiled.manifest.bsp_prefabs.iter().enumerate() {
        let label = format!("bsp_prefab #{}", idx + 1);
        let stock_ok = is_allowed_stock_path(&prefab.bsp_path, &world.allow_stock_paths);
        check_packaged_or_stock(pack_dir, &label, &prefab.bsp_path, &contents, stock_ok)?;
    }

    let mut manifest_dirty = false;
    if !scenario_zones.is_empty() && world.scenario.is_none() {
        return Err(ModkitError::Content(
            "egw_scenario_zone requires world.scenario".into(),
        ));
    }
    if let Some(path) = &world.scenario {
        let mut text = String::from_utf8(read_bounded_file(
            &pack_dir.join(path),
            etgold_bsp::scenario::MAX_BYTES as u64,
        )?)
        .map_err(|e| ModkitError::Content(format!("scenario UTF-8: {e}")))?;
        // Names are restricted to bare TOML keys and bounds are finite.
        // Appending also lets the parser reject collisions with inline zones.
        for (id, (centre, half)) in scenario_zones {
            text.push_str(&format!(
                "\n[zones.{id}]\ncentre = {:?}\nhalf = {:?}\n",
                centre.to_array(),
                half.to_array()
            ));
        }
        let rules = etgold_bsp::scenario::Definition::parse(&text).map_err(ModkitError::Content)?;
        for (path, _) in rules.radio.clips.values() {
            check_packaged_or_stock(pack_dir, "scenario radio", path, &contents, false)?;
        }
        for cue in &rules.cue {
            check_packaged_or_stock(pack_dir, "scenario sound", &cue.sound, &contents, false)?;
        }
        compiled.manifest.scenario = Some(text);
        compiled.manifest.version = etgold_bsp::scenario::FORMAT;
        manifest_dirty = true;
    }
    for (idx, spec_tile) in world.tiles.iter().enumerate() {
        if spec_tile.layer_surface_flags.is_empty() {
            continue;
        }
        if let Some(compiled_tile) = compiled.manifest.tiles.get_mut(idx) {
            let mut merged = compiled_tile.layer_surface_flags.clone();
            if merged.len() < spec_tile.layer_surface_flags.len() {
                merged.resize(
                    spec_tile.layer_surface_flags.len(),
                    compiled_tile.surface_flags,
                );
            }
            merged[..spec_tile.layer_surface_flags.len()]
                .copy_from_slice(&spec_tile.layer_surface_flags);
            compiled_tile.layer_surface_flags = merged;
            manifest_dirty = true;
        }
    }

    if apply_pack_water_volumes(world, &input.heightfields, &mut compiled)? {
        manifest_dirty = true;
    }

    let parsed_entities =
        etgold_bsp::parse_entities(&compiled.manifest.entity_string).unwrap_or_default();
    validate_entity_and_audio_refs(pack_dir, world, &parsed_entities, &contents)?;
    warn_unknown_vehicle_spawns(&parsed_entities, &custom_vehicles);

    if bake_pack_probes(world, &parsed_entities, &mut compiled, &mut contents)? {
        manifest_dirty = true;
    }

    if let Some(bounds_cfg) = &world.bounds {
        crate::bounds::apply_world_bounds(&mut compiled.manifest, bounds_cfg)
            .map_err(ModkitError::Content)?;
        manifest_dirty = true;
    }

    let tile_cutouts = package_pack_cutouts(
        pack_dir,
        world,
        &parsed_entities,
        &compiled.manifest.tiles,
        &mut contents,
    )?;

    package_pack_skybox_3d(pack_dir, world, &parsed_entities, &mut contents)?;

    if !compiled.manifest.tiles.is_empty() || !compiled.manifest.collision_brushes.is_empty() {
        let road_mask_img = if let Some(rel) = &world.road_mask {
            let full = pack_dir.join(rel);
            let bytes = read_bounded_file(&full, MAX_WORLD_SOURCE_BYTES)?;
            Some(
                crate::scatter::decode_gray_mask(&bytes, &full)
                    .map_err(|e| ModkitError::Content(format!("world.road_mask: {e}")))?,
            )
        } else {
            None
        };
        let (nav_path, nav_bytes) =
            crate::navmesh::bake_nav_for_compiled_world_with_cutouts_and_road_mask(
                &mut compiled.manifest,
                &compiled.heightfield_files,
                (!tile_cutouts.is_empty()).then_some(tile_cutouts.as_slice()),
                &crate::navmesh::NavBakeConfig::default(),
                road_mask_img.as_ref(),
            )?;
        manifest_dirty = true;
        contents.add(nav_path, nav_bytes, "baked navmesh")?;
    }

    if manifest_dirty {
        compiled
            .manifest
            .validate()
            .map_err(|e| ModkitError::Content(format!("compiled .egw manifest invalid: {e}")))?;
        compiled.refresh_manifest_toml().map_err(|e| {
            ModkitError::Content(format!("re-serialize compiled .egw manifest: {e}"))
        })?;
    }

    if let CommandMapMode::Auto {
        vfs_path,
        bounds_xy,
    } = cm_mode
    {
        let tga = generate_command_map_tga(
            &input.heightfields,
            &loaded_terrain.decoded_splats,
            &compiled.manifest.sun,
            &compiled.manifest.collision_brushes,
            bounds_xy,
            DEFAULT_COMMAND_MAP_SIZE,
        );
        contents.add(vfs_path, tga, "auto-generated command map")?;
    }

    let arena_path = format!("scripts/{}.arena", world.map);
    if !contents.contains_ci(&arena_path) {
        let arena_text = generate_arena_script(world, &ws_meta);
        contents.add(
            arena_path,
            arena_text.into_bytes(),
            "generated arena script",
        )?;
    }

    // `maps/<map>.egw` TOML plus its binary `maps/<map>.egwbin` instance/brush sidecar.
    for (path, bytes) in compiled.manifest_files().map_err(ModkitError::Content)? {
        contents.add(path, bytes, "compiled .egw manifest")?;
    }
    for (path, bytes) in compiled.heightfield_files {
        contents.add(path, bytes, "compiled heightfield tile")?;
    }
    for (path, bytes) in compiled.extra_files {
        contents.add(path, bytes, "compiled world companion")?;
    }

    Ok(contents)
}

/// Builds a combined TrenchBroom terrain preview `.glb` covering all heightfield tiles of a
/// `[world]` pack (or built-in world directory such as `maps/ironvalley`)
/// and writes it to `out_glb`.
///
/// # Errors
/// Returns [`ModkitError`] if the pack manifest or heightfields are invalid, there are no terrain
/// tiles, or writing `out_glb` fails.
pub fn build_terrain_preview_for_pack(
    pack_dir: &Path,
    out_glb: &Path,
    resolution: Option<u32>,
) -> Result<PathBuf, ModkitError> {
    let res = resolution.unwrap_or(DEFAULT_PREVIEW_RESOLUTION);
    if !(2..=MAX_PREVIEW_RESOLUTION).contains(&res) {
        return Err(ModkitError::Content(format!(
            "preview resolution {res} must be in 2..={MAX_PREVIEW_RESOLUTION}"
        )));
    }

    let manifest_path = pack_dir.join(MANIFEST_FILE);
    let heightfields = if manifest_path.exists() {
        let text = fs::read_to_string(&manifest_path).map_err(io_err(&manifest_path))?;
        let manifest = Manifest::parse(&text, &manifest_path)?;
        let world = manifest.world.as_ref().ok_or_else(|| {
            ModkitError::Content(format!(
                "{} does not define a [world] table",
                manifest_path.display()
            ))
        })?;
        load_world_terrain(pack_dir, world, false)?.heightfields
    } else if let Some(compiled) = crate::world::compile_builtin_world(pack_dir) {
        let compiled = compiled.map_err(ModkitError::Content)?;
        let mut tiles = Vec::with_capacity(compiled.manifest.tiles.len());
        for (tile, (_, ehf_bytes)) in compiled
            .manifest
            .tiles
            .iter()
            .zip(&compiled.heightfield_files)
        {
            let data = EgwHeightfieldTileData::decode_ehf(ehf_bytes)
                .map_err(|e| ModkitError::Content(format!("invalid compiled EHF1 tile: {e}")))?;
            tiles.push(HeightfieldTileInput {
                origin_xy: tile.origin_xy,
                tile_size: tile.tile_size,
                min_z: data.min_z,
                max_z: data.max_z,
                resolution: data.width,
                samples: data.samples,
                surface_flags: tile.surface_flags,
                splat_path: tile.splat_path.clone(),
                material_layers: tile.material_layers.clone(),
            });
        }
        tiles
    } else {
        let _ = fs::read_to_string(&manifest_path).map_err(io_err(&manifest_path))?;
        Vec::new()
    };

    let preview_tiles: Vec<TerrainPreviewTile<'_>> = heightfields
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
    let glb =
        build_multi_tile_terrain_preview_glb(&preview_tiles, res).map_err(ModkitError::Content)?;

    if let Some(parent) = out_glb.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    fs::write(out_glb, glb).map_err(io_err(out_glb))?;
    Ok(out_glb.to_owned())
}
