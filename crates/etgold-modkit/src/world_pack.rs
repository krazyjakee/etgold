//! Data-driven ETGold World (`.egw`) pack compilation and `.pk3` assembly (issue #140).
//!
//! When `pack.toml` defines a `[world]` table, [`assemble_world_pack`] validates all local asset
//! references, compiles the TrenchBroom `.map`, `EHF1` heightfield tiles, `col_*` prop collision
//! hulls (including stock-model proxies), and companion `.egwsurf` surfaces, and packages runtime
//! `.glb` props, LODs, splat maps, textures, shaders, levelshots, and `CREDITS.md` while skipping
//! Blender authoring sources (`.blend`, `.blend1`, ...).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::{Component, Path, PathBuf};

use etgold_bsp::egw::{EgwHeightfieldCutoutMask, EgwProbeGrid, EgwSkybox3d};
use etgold_bsp::{
    BspEntity, EGW_HARD_COORD_BOUND, EGW_SURFACE_FORMAT_VERSION, EgwCommandMap, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwInstance, EgwLodEntry, EgwMaterialRef, EgwSunLight, EgwSurfaceTable,
    EgwTerritoryRegion, MAX_EGW_INSTANCES,
};
use image::{ImageReader, RgbaImage};

use crate::command_map::{
    DEFAULT_COMMAND_MAP_SIZE, generate_command_map_tga, heightfield_bounds_xy,
};
use crate::manifest::{
    DEFAULT_WORLD_LOD1_DISTANCE, Manifest, WorldGrassSpec, WorldInstanceSpec, WorldSpec,
};
use crate::scatter::compile_world_scatter;
use crate::terrain_import::{load_world_terrain, read_bounded_file};
use crate::trenchbroom::{
    DEFAULT_PREVIEW_RESOLUTION, MAX_PREVIEW_RESOLUTION, TerrainPreviewTile,
    build_multi_tile_terrain_preview_glb,
};
use crate::world::{
    CompiledWorld, HeightfieldTileInput, MapInspection, WorldCompileInput, WorldspawnMetadata,
    compile_world_with_territories, inspect_trenchbroom_map,
};
use crate::{
    Contents, EntrySource, MANIFEST_FILE, ModkitError, SOURCE_DIR, collect_files,
    compile_manifest_models, io_err,
};

/// Standard W:ET `pak0.pk3` stock model prefixes allowed when `[world] allow_stock_models = true`.
const STOCK_MODEL_PREFIXES: &[&str] = &[
    "models/ammo/",
    "models/furniture/",
    "models/mapobjects/",
    "models/multiplayer/",
    "models/players/",
    "models/props/",
    "models/weapons2/",
];

/// Upper bound on compile-time-only source files (`.map`, `.ehf`, collision proxy `.glb`).
const MAX_WORLD_SOURCE_BYTES: u64 = 64 << 20;
/// Maximum image dimension accepted when decoding levelshots or splat maps.
const MAX_WORLD_IMAGE_DIM: u32 = 4096;
/// Maximum decoder allocation budget for levelshots or splat maps (64 MiB).
const MAX_WORLD_IMAGE_ALLOC: u64 = 64 << 20;

/// Whether a lowercased file extension is a Blender authoring file (`.blend`, `.blend1`, ...).
fn is_blender_source_ext(ext: &str) -> bool {
    ext.strip_prefix("blend")
        .is_some_and(|rest| rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Extensions stripped from `src/` in `[world]` packs (runtime `.glb` props are kept).
fn is_excluded_world_src_ext(ext: &str) -> bool {
    ext == "gltf" || is_blender_source_ext(ext)
}

/// Joins `rel` onto `pack_dir`, normalizing away `.` components for exact path comparisons.
fn clean_pack_path(pack_dir: &Path, rel: &Path) -> PathBuf {
    let mut out = pack_dir.to_path_buf();
    for c in rel.components() {
        if let Component::Normal(part) = c {
            out.push(part);
        }
    }
    out
}

/// Returns the `/`-separated VFS path of `path` if it lies directly under `src_root`.
fn src_vfs_lower(path: &Path, src_root: &Path) -> Option<String> {
    let rel = path.strip_prefix(src_root).ok()?;
    let parts = rel
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join("/").to_ascii_lowercase())
}

fn is_allowed_stock_path(vfs_path: &str, allow_stock_paths: &[String]) -> bool {
    let lower = vfs_path.to_ascii_lowercase();
    allow_stock_paths.iter().any(|allowed| {
        let allowed_lower = allowed.to_ascii_lowercase();
        if allowed_lower.ends_with('/') {
            lower.starts_with(&allowed_lower)
        } else {
            lower == allowed_lower
        }
    })
}

fn is_allowed_stock_model(vfs_path: &str, world: &WorldSpec) -> bool {
    if is_allowed_stock_path(vfs_path, &world.allow_stock_paths) {
        return true;
    }
    if !world.allow_stock_models {
        return false;
    }
    let lower = vfs_path.to_ascii_lowercase();
    let is_stock_ext = lower.ends_with(".md3") || lower.ends_with(".mdc");
    is_stock_ext
        && STOCK_MODEL_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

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

fn check_packaged_or_stock(
    pack_dir: &Path,
    label: &str,
    vfs_path: &str,
    contents: &Contents,
    allowed_as_stock: bool,
) -> Result<(), ModkitError> {
    if contents.contains_ci(vfs_path) || allowed_as_stock {
        return Ok(());
    }
    let expected = pack_dir.join(SOURCE_DIR).join(vfs_path);
    Err(ModkitError::Content(format!(
        "{label} references missing asset '{vfs_path}' (expected at '{}'); \
         add it under src/ or permit stock VFS paths in [world]",
        expected.display()
    )))
}

/// Image extensions the client tries for an extension-less texture / shader-image path.
const TEXTURE_EXTS: &[&str] = &["tga", "png", "jpg", "jpeg", "dds", "ktx2"];

/// Whether `contents` packages `path` itself or `path` plus any [`TEXTURE_EXTS`] extension.
fn contents_has_texture(contents: &Contents, path: &str) -> bool {
    contents.contains_ci(path)
        || TEXTURE_EXTS
            .iter()
            .any(|ext| contents.contains_ci(&format!("{path}.{ext}")))
}

/// Upper bound on a packaged `.shader` script read while resolving shader references.
const MAX_SHADER_SCRIPT_BYTES: u64 = 4 << 20;

/// Whether a packaged `scripts/*.shader` file declares a shader named `name` (a line holding
/// only the name, as in id Tech 3 shader scripts).
fn pack_defines_shader(contents: &Contents, name: &str) -> bool {
    let wanted = name.trim();
    contents.files.iter().any(|(path, source)| {
        let lower = path.to_ascii_lowercase();
        if !lower.starts_with("scripts/") || !lower.ends_with(".shader") {
            return false;
        }
        let text = match source {
            EntrySource::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            EntrySource::File(src) => {
                let small = fs::metadata(src).is_ok_and(|m| m.len() <= MAX_SHADER_SCRIPT_BYTES);
                if !small {
                    return false;
                }
                match fs::read(src) {
                    Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    Err(_) => return false,
                }
            }
        };
        text.lines().any(|line| {
            let line = line.split("//").next().unwrap_or("").trim();
            line.eq_ignore_ascii_case(wanted)
        })
    })
}

fn decode_bounded_image(bytes: &[u8], path: &Path) -> Result<RgbaImage, ModkitError> {
    let mut reader = match image::ImageFormat::from_path(path) {
        Ok(fmt) => ImageReader::with_format(Cursor::new(bytes), fmt),
        Err(_) => ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| ModkitError::Content(format!("read image '{}': {e}", path.display())))?,
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_WORLD_IMAGE_DIM);
    limits.max_image_height = Some(MAX_WORLD_IMAGE_DIM);
    limits.max_alloc = Some(MAX_WORLD_IMAGE_ALLOC);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| ModkitError::Content(format!("invalid image '{}': {e}", path.display())))?;
    Ok(img.to_rgba8())
}

fn title_case_stem(stem: &str) -> String {
    stem.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().collect::<String>();
                    out.push_str(chars.as_str());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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

enum CommandMapMode {
    Explicit(Option<EgwCommandMap>),
    Auto {
        vfs_path: String,
        bounds_xy: ([f32; 2], [f32; 2]),
    },
}

fn validate_world_asset_refs(
    pack_dir: &Path,
    world: &WorldSpec,
    ws_meta: &WorldspawnMetadata,
    map_instances: &[EgwInstance],
    contents: &Contents,
) -> Result<(), ModkitError> {
    if let Some(cm) = &world.command_map {
        if !cm.eq_ignore_ascii_case("auto") {
            let stock_ok = is_allowed_stock_path(cm, &world.allow_stock_paths);
            check_packaged_or_stock(pack_dir, "[world] command_map", cm, contents, stock_ok)?;
        }
    } else if let Some(cm) = &ws_meta.egw_command_map
        && !cm.eq_ignore_ascii_case("auto")
    {
        let stock_ok = is_allowed_stock_path(cm, &world.allow_stock_paths);
        check_packaged_or_stock(pack_dir, "worldspawn command_map", cm, contents, stock_ok)?;
    }

    for (idx, tile) in world.tiles.iter().enumerate() {
        if let Some(splat) = &tile.splat_path {
            let label = format!("[[world.tiles]] #{} splat_path", idx + 1);
            let stock_ok = is_allowed_stock_path(splat, &world.allow_stock_paths);
            check_packaged_or_stock(pack_dir, &label, splat, contents, stock_ok)?;
        }
    }

    for (idx, inst) in world.instances.iter().enumerate() {
        let model_label = format!("[[world.instances]] #{} model", idx + 1);
        let stock_ok = is_allowed_stock_model(&inst.model, world);
        check_packaged_or_stock(pack_dir, &model_label, &inst.model, contents, stock_ok)?;

        if let Some(lod1) = &inst.lod1_model {
            let lod_label = format!("[[world.instances]] #{} lod1_model", idx + 1);
            let lod_stock_ok = is_allowed_stock_model(lod1, world);
            check_packaged_or_stock(pack_dir, &lod_label, lod1, contents, lod_stock_ok)?;
        }

        for (lod_idx, lod) in inst.lod_models.iter().enumerate() {
            let lod_label = format!(
                "[[world.instances]] #{} lod_models[{}]",
                idx + 1,
                lod_idx + 1
            );
            let lod_stock_ok = is_allowed_stock_model(&lod.model, world);
            check_packaged_or_stock(pack_dir, &lod_label, &lod.model, contents, lod_stock_ok)?;
        }
    }

    for (idx, inst) in map_instances.iter().enumerate() {
        let model_label = format!("misc_gltf_prop #{} model", idx + 1);
        let path = &inst.model_path;
        let stock_ok = is_allowed_stock_model(path, world);
        check_packaged_or_stock(pack_dir, &model_label, path, contents, stock_ok)?;
        for lod in &inst.lod_models {
            let lod_label = format!("misc_gltf_prop #{} lod1_model", idx + 1);
            let lod_path = &lod.model_path;
            let lod_ok = is_allowed_stock_model(lod_path, world);
            check_packaged_or_stock(pack_dir, &lod_label, lod_path, contents, lod_ok)?;
        }
    }

    if let Some(mask) = &world.grass_mask {
        let stock_ok = is_allowed_stock_path(mask, &world.allow_stock_paths);
        check_packaged_or_stock(pack_dir, "[world] grass_mask", mask, contents, stock_ok)?;
    }
    for (idx, grass) in world.grass.iter().enumerate() {
        let label = format!("[[world.grass]] #{} ({}) texture", idx + 1, grass.name);
        let found = is_allowed_stock_path(&grass.texture, &world.allow_stock_paths)
            || contents_has_texture(contents, &grass.texture)
            || pack_defines_shader(contents, &grass.texture);
        check_packaged_or_stock(pack_dir, &label, &grass.texture, contents, found)?;
    }

    for (rule_idx, rule) in world.scatter.iter().enumerate() {
        for (prop_idx, prop) in rule.props.iter().enumerate() {
            let label = format!(
                "[[world.scatter]] #{} props[{}] model",
                rule_idx + 1,
                prop_idx + 1
            );
            let stock_ok = is_allowed_stock_model(&prop.model, world);
            check_packaged_or_stock(pack_dir, &label, &prop.model, contents, stock_ok)?;
            if let Some(lod1) = &prop.lod1_model {
                let lod_label = format!(
                    "[[world.scatter]] #{} props[{}] lod1_model",
                    rule_idx + 1,
                    prop_idx + 1
                );
                let lod_ok = is_allowed_stock_model(lod1, world);
                check_packaged_or_stock(pack_dir, &lod_label, lod1, contents, lod_ok)?;
            }
        }
    }

    Ok(())
}

fn resolve_command_map_mode(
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
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: 0,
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

    let mut manifest_dirty = apply_pack_water_volumes(world, &input.heightfields, &mut compiled)?;

    let parsed_entities =
        etgold_bsp::parse_entities(&compiled.manifest.entity_string).unwrap_or_default();
    warn_unknown_vehicle_spawns(&parsed_entities, &custom_vehicles);

    if bake_pack_probes(world, &parsed_entities, &mut compiled, &mut contents)? {
        manifest_dirty = true;
    }

    if let Some(bounds_cfg) = &world.bounds {
        crate::bounds::apply_world_bounds(&mut compiled.manifest, bounds_cfg)
            .map_err(ModkitError::Content)?;
        manifest_dirty = true;
    }

    package_pack_cutouts(
        pack_dir,
        world,
        &parsed_entities,
        &compiled.manifest.tiles,
        &mut contents,
    )?;

    package_pack_skybox_3d(pack_dir, world, &parsed_entities, &mut contents)?;

    if !compiled.manifest.tiles.is_empty() || !compiled.manifest.collision_brushes.is_empty() {
        let (nav_path, nav_bytes) = crate::navmesh::bake_nav_for_compiled_world(
            &mut compiled.manifest,
            &compiled.heightfield_files,
            &crate::navmesh::NavBakeConfig::default(),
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

/// Validates every asset path and packaged `.glb` referenced by custom `.vehicle.toml` definitions.
fn validate_custom_vehicle_assets(
    pack_dir: &Path,
    world: &WorldSpec,
    custom_vehicles: &[crate::vehicles::PackagedVehicleDef],
    contents: &Contents,
) -> Result<(), ModkitError> {
    for veh in custom_vehicles {
        crate::vehicles::validate_vehicle_def_assets(
            pack_dir,
            &veh.definition,
            world.allow_stock_models,
            &world.allow_stock_paths,
            |p| contents.contains_ci(p),
        )?;

        let glb_paths = std::iter::once(veh.definition.render.model_lod0.as_str())
            .chain(veh.definition.render.model_lod1.as_deref())
            .chain(veh.definition.render.damaged_model.as_deref());
        for path in glb_paths {
            if !path.to_ascii_lowercase().ends_with(".glb") {
                continue;
            }
            let Some((_, source)) = contents
                .files
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(path))
            else {
                continue;
            };
            let bytes = match source {
                EntrySource::Bytes(b) => b.clone(),
                EntrySource::File(disk) => read_bounded_file(disk, MAX_WORLD_SOURCE_BYTES)?,
            };
            crate::vehicles::validate_packaged_vehicle_glb(path, &bytes, &veh.definition)?;
        }
    }
    Ok(())
}

/// Logs an authoring warning if any `vehicle_spawn` entity references a `vehicle_type` that is
/// neither built-in (`tank`, `transport_truck`, `truck`) nor packaged in `vehicles/`.
fn warn_unknown_vehicle_spawns(
    entities: &[BspEntity],
    custom_vehicles: &[crate::vehicles::PackagedVehicleDef],
) {
    for ent in entities {
        if ent.classname() != Some("vehicle_spawn") {
            continue;
        }
        let Some(raw) = ent.get("vehicle_type") else {
            continue;
        };
        let norm = raw.trim().to_ascii_lowercase();
        let is_builtin = matches!(norm.as_str(), "tank" | "transport_truck" | "truck");
        let is_custom = custom_vehicles.iter().any(|v| v.definition.name == norm);
        if !is_builtin && !is_custom {
            tracing::warn!(
                vehicle_type = raw,
                "vehicle_spawn references unknown vehicle_type (not built-in or packaged in \
                 vehicles/); spawn will be skipped unless provided by another PK3"
            );
        }
    }
}

/// Compiles `[[world.water]]` planes/volumes into `CONTENTS_WATER` collision brushes, `.egwsurf`
/// top-surface faces, and `worldspawn.waterfogvars` (#152).
fn apply_pack_water_volumes(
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

    if !surface_table.faces.is_empty() {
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

/// Validates and packages `[world.skybox_3d]` (merged with any TrenchBroom `sky_camera` entity)
/// as a visual-only `.glb` asset plus a validated `maps/<map>.egwsky` companion (#147).
fn package_pack_skybox_3d(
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

    let companion = skybox.to_bsp_companion();
    companion
        .validate()
        .map_err(|e| ModkitError::Content(format!("invalid 3D skybox companion: {e}")))?;
    let toml_text = companion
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

/// Bakes an `EPV1` volumetric interior lighting probe grid (`maps/<map>/probes.epv1`) and wires
/// `manifest.probe_volume.probe_data_path` (#154).
fn bake_pack_probes(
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

    // Keep explicit interior probe volumes / point-lit maps high-res (leaving rounding headroom
    // below MAX_EGW_PROBE_CELLS), while keeping large outdoor-only packs fast at compile time.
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

/// Builds and packages per-tile `ECM1` heightfield cutout masks (`maps/<map>/tile_<i>.ecm1`)
/// from TrenchBroom `func_terrain_cutout` / `trigger_terrain_cutout` volumes, an optional
/// world-level cutout PNG, and optional per-tile PNG / `.ecm1` masks (#154).
fn package_pack_cutouts(
    pack_dir: &Path,
    world: &WorldSpec,
    parsed_entities: &[BspEntity],
    tiles: &[EgwHeightfieldTile],
    contents: &mut Contents,
) -> Result<(), ModkitError> {
    if tiles.is_empty() {
        return Ok(());
    }
    let tb_cutouts = crate::cutout::extract_cutout_volumes(parsed_entities);
    let has_tile_cutouts = world.tiles.iter().any(|t| t.cutout_mask.is_some());
    if tb_cutouts.is_empty() && world.cutout_mask.is_none() && !has_tile_cutouts {
        return Ok(());
    }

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
        let mut mask = crate::cutout::HeightfieldCutoutMask::for_tile(tile)
            .map_err(|e| ModkitError::Content(format!("tile {idx} cutout mask: {e}")))?;

        for vol in &tb_cutouts {
            mask.stamp_world_aabb(tile, vol.mins, vol.maxs);
        }

        if let Some((gray, mins_xy, maxs_xy)) = &world_gray {
            let world_mask = crate::cutout::HeightfieldCutoutMask::from_world_luma8_region(
                gray, tile, *mins_xy, *maxs_xy,
            )
            .map_err(|e| ModkitError::Content(format!("tile {idx} world cutout mask: {e}")))?;
            mask.union_with(&world_mask)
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
                crate::cutout::HeightfieldCutoutMask::decode_ecm1(&bytes)
            } else {
                crate::cutout::HeightfieldCutoutMask::from_png_bytes(
                    &bytes,
                    tile.resolution - 1,
                    tile.resolution - 1,
                )
            }
            .map_err(|e| {
                ModkitError::Content(format!("tile {idx} cutout_mask '{}': {e}", rel.display()))
            })?;
            mask.union_with(&tile_mask)
                .map_err(|e| ModkitError::Content(format!("tile {idx} cutout union: {e}")))?;
        }

        if !mask.is_empty() {
            let ecm_bytes = mask.encode_ecm1();
            EgwHeightfieldCutoutMask::decode_ecm1(&ecm_bytes).map_err(|e| {
                ModkitError::Content(format!("validate tile {idx} ECM1 cutout: {e}"))
            })?;
            let vfs_path = EgwHeightfieldCutoutMask::vfs_path_for_tile(&tile.height_path);
            contents.add(vfs_path, ecm_bytes, "heightfield ECM1 cutout mask")?;
        }
    }

    Ok(())
}

/// Builds a combined TrenchBroom terrain preview `.glb` covering all heightfield tiles of a
/// `[world]` pack (or built-in world directory such as `maps/tank_arena` / `maps/iron_valley`)
/// and writes it to `out_glb`.
///
/// `resolution` caps the sample grid per axis of each tile (`2..=MAX_PREVIEW_RESOLUTION`,
/// defaulting to [`DEFAULT_PREVIEW_RESOLUTION`]).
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
    } else if let Some(name) = pack_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|name| crate::world::BUILTIN_WORLDS.contains(name))
    {
        let compiled = match name {
            "tank_arena" => crate::world::compile_tank_arena().map_err(ModkitError::Content)?,
            "iron_valley" => crate::showcase::compile_iron_valley_from(Some(pack_dir))
                .map_err(ModkitError::Content)?,
            _ => unreachable!(),
        };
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Read;
    use std::path::{Path, PathBuf};

    use etgold_bsp::{EgwHeightfieldTileData, EgwManifest, EgwSurfaceTable};
    use etgold_physics::{CONTENTS_SOLID, CollisionWorld, EgwCollisionWorld};
    use glam::Vec3;
    use zip::CompressionMethod;

    use crate::glb::{GeoAccum, GlbBuilder, oriented_box_mesh};
    use crate::{build_pack, validate_pack};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("etgold-world-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch dir");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write");
    }

    fn read_pk3(path: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut archive =
            zip::ZipArchive::new(std::fs::File::open(path).expect("open")).expect("zip");
        let mut out = BTreeMap::new();
        for i in 0..archive.len() {
            let mut file = archive.by_index(i).expect("entry");
            assert_eq!(file.compression(), CompressionMethod::Deflated);
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).expect("read");
            out.insert(file.name().expect("utf-8 name").into_owned(), bytes);
        }
        out
    }

    fn test_prop_with_col_glb(col_name: &str) -> Vec<u8> {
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
        let col = b.add_collision_mesh(col_name, &v, &t).expect("col");
        let n0 = b.add_node("crate", Some(mesh), Vec3::ZERO, Vec::new());
        let n1 = b.add_node(col_name, Some(col), Vec3::ZERO, Vec::new());
        b.finish(vec![n0, n1]).expect("glb")
    }

    fn test_textured_map() -> &'static str {
        r#"
{
"classname" "worldspawn"
"message" "Test Valley"
{
( -64 -64 0 ) ( -64 64 0 ) ( -64 -64 64 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( 64 -64 0 ) ( 64 -64 64 ) ( 64 64 0 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -64 -64 0 ) ( -64 -64 64 ) ( 64 -64 0 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -64 64 0 ) ( 64 64 0 ) ( -64 64 64 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -64 -64 0 ) ( 64 -64 0 ) ( -64 64 0 ) textures/common/caulk 0 0 0 1 1
( -64 -64 64 ) ( -64 64 64 ) ( 64 -64 64 ) textures/town_roof/roof_c02 0 0 0 0.5 0.5
}
}
{
"classname" "info_player_deathmatch"
"origin" "0 256 32"
}
"#
    }

    #[test]
    fn builds_world_pack_end_to_end_keeping_glbs_and_excluding_blend_files() {
        let scratch = Scratch::new("e2e");
        let pack_dir = scratch.0.join("test_valley");
        let out_dir = scratch.0.join("dist");

        let ehf = EgwHeightfieldTileData {
            width: 3,
            height: 3,
            min_z: -64.0,
            max_z: 128.0,
            samples: vec![21845; 9],
        }
        .encode_ehf();

        let manifest = r#"
[pack]
name = "test_valley"
version = 2

[world]
map = "test_valley"
trenchbroom_map = "maps/test_valley.map"
command_map = "levelshots/test_valley_cc.tga"
command_map_mins = [-2048.0, -2048.0]
command_map_maxs = [2048.0, 2048.0]
include_vehicles = true
allow_stock_models = true

[world.sun]
direction = [-0.4, -0.3, -0.86]
color = [1.0, 0.96, 0.9]
intensity = 3.2
ambient = [0.24, 0.27, 0.31]

[world.collision_proxies]
"models/mapobjects/sandbags/sandbags.md3" = "collision/sandbags_col.glb"

[[world.tiles]]
origin_xy = [-2048.0, -2048.0]
tile_size = 2048.0
height_file = "terrain/tile_0.ehf"
splat_path = "maps/test_valley/splat_0.tga"
material_layers = ["terrain/dirt"]

[[world.tiles]]
origin_xy = [0.0, -2048.0]
tile_size = 2048.0
flat_height = 0.0
resolution = 3

[[world.materials]]
name = "terrain/dirt"
fallback_path = "textures/temperate_sd/dirt3"

[[world.instances]]
model = "models/prop.glb"
origin = [256.0, 0.0, 0.0]
angles_deg = [0.0, 0.0, 0.0]
scale = 1.0
lod1_model = "models/prop_lod1.glb"
lod1_distance = 3072.0

[[world.instances]]
model = "models/mapobjects/sandbags/sandbags.md3"
origin = [512.0, 0.0, 0.0]
"#;

        write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
        write_file(
            &pack_dir.join("maps/test_valley.map"),
            test_textured_map().as_bytes(),
        );
        write_file(&pack_dir.join("terrain/tile_0.ehf"), &ehf);
        write_file(
            &pack_dir.join("collision/sandbags_col.glb"),
            &test_prop_with_col_glb("col_rubble_bags"),
        );
        write_file(
            &pack_dir.join("src/models/prop.glb"),
            &test_prop_with_col_glb("col_wood_crate"),
        );
        write_file(
            &pack_dir.join("src/models/prop_lod1.glb"),
            &test_prop_with_col_glb("col_wood_crate"),
        );
        write_file(&pack_dir.join("src/models/prop.blend"), b"BLENDER-v300");
        write_file(&pack_dir.join("src/models/prop.blend1"), b"BLENDER-backup");
        write_file(&pack_dir.join("src/maps/test_valley/splat_0.tga"), b"splat");
        write_file(&pack_dir.join("src/levelshots/test_valley_cc.tga"), b"cc");
        write_file(
            &pack_dir.join("src/scripts/test_valley.arena"),
            b"{ map \"test_valley\" }\n",
        );
        write_file(&pack_dir.join("CREDITS.md"), b"# Credits\n");

        validate_pack(&pack_dir).expect("validate world pack");
        let report = build_pack(&pack_dir, &out_dir).expect("build world pack");
        assert_eq!(report.pk3, out_dir.join("test_valley_v2.pk3"));

        let files = read_pk3(&report.pk3);
        for required in [
            "CREDITS.md",
            "levelshots/test_valley_cc.tga",
            "maps/test_valley.egw",
            "maps/test_valley.egwsurf",
            "maps/test_valley/splat_0.tga",
            "maps/test_valley/tile_0.ehf",
            "maps/test_valley/tile_1.ehf",
            "models/prop.glb",
            "models/prop_lod1.glb",
            "models/vehicles/tank_lod0.glb",
            "models/vehicles/transport_truck_lod0.glb",
            "scripts/test_valley.arena",
        ] {
            assert!(files.contains_key(required), "missing entry {required}");
        }
        assert!(!files.contains_key("models/prop.blend"));
        assert!(!files.contains_key("models/prop.blend1"));
        assert!(!files.contains_key("collision/sandbags_col.glb"));
        assert!(!files.contains_key("maps/test_valley.map"));

        let egw_text = std::str::from_utf8(&files["maps/test_valley.egw"]).expect("utf8");
        let bin = files.get("maps/test_valley.egwbin").map(Vec::as_slice);
        let egw = EgwManifest::parse_with_sidecar(egw_text, bin).expect("valid egw");
        assert_eq!(egw.name, "test_valley");
        assert_eq!(egw.tiles.len(), 2);
        assert_eq!(egw.instances.len(), 2);
        assert_eq!(egw.instances[0].lod_models.len(), 1);
        let lod1_path = &egw.instances[0].lod_models[0].model_path;
        assert_eq!(lod1_path, "models/prop_lod1.glb");
        // 1 worldspawn brush + 1 prop.glb col_* brush + 1 stock sandbags proxy col_* brush.
        assert_eq!(egw.collision_brushes.len(), 3);

        let surf_text = std::str::from_utf8(&files["maps/test_valley.egwsurf"]).expect("utf8");
        let surf = EgwSurfaceTable::parse(surf_text).expect("valid egwsurf");
        assert_eq!(surf.faces.len(), 5);

        let world = EgwCollisionWorld::from_manifest(&egw, Vec::new());
        assert_ne!(
            world.point_contents(Vec3::new(256.0, 0.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );
        assert_ne!(
            world.point_contents(Vec3::new(512.0, 0.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );

        // Deterministic output: rebuilding gives a byte-identical .pk3.
        let first = std::fs::read(&report.pk3).expect("read pk3");
        build_pack(&pack_dir, &out_dir).expect("rebuild");
        assert_eq!(std::fs::read(&report.pk3).expect("read pk3 again"), first);
    }

    #[test]
    fn rejects_missing_local_assets_and_enforces_stock_allowlist() {
        let scratch = Scratch::new("missing");
        let pack_dir = scratch.0.join("bad_world");
        let out_dir = scratch.0.join("dist");

        // Missing local .glb model fails build and validate with actionable error.
        let missing_model = r#"
[pack]
name = "bad_world"
version = 1

[world]
map = "bad_world"
allow_stock_models = true

[[world.instances]]
model = "models/missing.glb"
origin = [0.0, 0.0, 0.0]
"#;
        write_file(&pack_dir.join("pack.toml"), missing_model.as_bytes());
        let err = build_pack(&pack_dir, &out_dir).expect_err("missing glb must fail");
        assert!(err.to_string().contains("models/missing.glb"), "{err}");
        assert!(validate_pack(&pack_dir).is_err());

        // Missing lod1_model fails.
        write_file(
            &pack_dir.join("src/models/prop.glb"),
            &test_prop_with_col_glb("col_prop"),
        );
        let missing_lod = r#"
[pack]
name = "bad_world"
version = 1

[world]
map = "bad_world"

[[world.instances]]
model = "models/prop.glb"
origin = [0.0, 0.0, 0.0]
lod1_model = "models/prop_lod1.glb"
"#;
        write_file(&pack_dir.join("pack.toml"), missing_lod.as_bytes());
        let err = build_pack(&pack_dir, &out_dir).expect_err("missing lod1 must fail");
        assert!(err.to_string().contains("models/prop_lod1.glb"), "{err}");

        // Missing splat_path fails.
        let missing_splat = r#"
[pack]
name = "bad_world"
version = 1

[world]
map = "bad_world"

[[world.tiles]]
origin_xy = [0.0, 0.0]
tile_size = 1024.0
flat_height = 0.0
splat_path = "maps/bad_world/splat_0.tga"
"#;
        write_file(&pack_dir.join("pack.toml"), missing_splat.as_bytes());
        let err = build_pack(&pack_dir, &out_dir).expect_err("missing splat must fail");
        assert!(err.to_string().contains("splat_0.tga"), "{err}");

        // Missing command_map fails.
        let missing_cm = r#"
[pack]
name = "bad_world"
version = 1

[world]
map = "bad_world"
command_map = "levelshots/bad_world_cc.tga"
command_map_mins = [-1024.0, -1024.0]
command_map_maxs = [1024.0, 1024.0]
"#;
        write_file(&pack_dir.join("pack.toml"), missing_cm.as_bytes());
        let err = build_pack(&pack_dir, &out_dir).expect_err("missing command_map must fail");
        assert!(err.to_string().contains("bad_world_cc.tga"), "{err}");

        // Stock .md3 fails unless allow_stock_models or allow_stock_paths permits it.
        let disallowed_stock = r#"
[pack]
name = "bad_world"
version = 1

[world]
map = "bad_world"

[[world.instances]]
model = "models/mapobjects/sandbags/sandbags.md3"
origin = [0.0, 0.0, 0.0]
"#;
        write_file(&pack_dir.join("pack.toml"), disallowed_stock.as_bytes());
        let err = build_pack(&pack_dir, &out_dir).expect_err("disallowed stock model must fail");
        assert!(err.to_string().contains("sandbags.md3"), "{err}");

        let allowed_stock = disallowed_stock.replace(
            "map = \"bad_world\"",
            "map = \"bad_world\"\nallow_stock_models = true",
        );
        write_file(&pack_dir.join("pack.toml"), allowed_stock.as_bytes());
        validate_pack(&pack_dir).expect("allowed stock model should validate");
    }

    #[test]
    fn compiles_map_props_worldspawn_overrides_auto_command_map_and_arena_levelshot() {
        let scratch = Scratch::new("trio");
        let pack_dir = scratch.0.join("ridge_watch");
        let out_dir = scratch.0.join("dist");

        let map_text = r#"
{
"classname" "worldspawn"
"message" "Worldspawn Fallback Title"
"sun_direction" "-0.5 -0.3 -0.81"
"sun_color" "255 230 204"
"sun_intensity" "2.0"
"ambient_color" "51 51 76.5"
}
{
"classname" "misc_gltf_prop"
"model" "models/crate.glb"
"origin" "256 128 0"
"angle" "90"
"lod1_model" "models/crate_lod1.glb"
"lod1_dist" "2500"
}
{
"classname" "misc_gltf_prop"
"model" "models/mapobjects/sandbags/sandbags.md3"
"origin" "-128 64 0"
}
{
"classname" "info_player_deathmatch"
"origin" "0 0 32"
}
"#;

        let manifest = r#"
[pack]
name = "ridge_watch"
version = 1

[world]
map = "ridge_watch"
trenchbroom_map = "maps/ridge_watch.map"
title = "Ridge \"Alpha\" Watch"
description = "Hold the ridge.\nPush east."
gametypes = ["wolfmp", "wolfsw"]
axis_respawntime = 22
allied_respawntime = 18
timelimit = 35
levelshot = "assets/loading.png"
allow_stock_models = true

[world.sun]
intensity = 4.0

[world.collision_proxies]
"models/mapobjects/sandbags/sandbags.md3" = "collision/sandbags_col.glb"

[[world.tiles]]
origin_xy = [-1024.0, -1024.0]
tile_size = 2048.0
resolution = 3
min_z = 0.0
max_z = 256.0
samples = [0, 16384, 32768, 8192, 32768, 49152, 16384, 49152, 65535]
"#;

        let mut png = Vec::new();
        image::RgbaImage::from_pixel(16, 16, image::Rgba([60, 110, 180, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("encode png");

        write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
        write_file(&pack_dir.join("maps/ridge_watch.map"), map_text.as_bytes());
        write_file(&pack_dir.join("assets/loading.png"), &png);
        write_file(
            &pack_dir.join("collision/sandbags_col.glb"),
            &test_prop_with_col_glb("col_rubble_bags"),
        );
        write_file(
            &pack_dir.join("src/models/crate.glb"),
            &test_prop_with_col_glb("col_wood_crate"),
        );
        write_file(
            &pack_dir.join("src/models/crate_lod1.glb"),
            &test_prop_with_col_glb("col_wood_crate"),
        );

        validate_pack(&pack_dir).expect("validate");
        let report = build_pack(&pack_dir, &out_dir).expect("build");
        let files = read_pk3(&report.pk3);

        // #145: auto-generated hill-shaded command map TGA present and valid.
        let cc_bytes = files
            .get("levelshots/ridge_watch_cc.tga")
            .expect("auto command map tga");
        let cc_img = image::load_from_memory_with_format(cc_bytes, image::ImageFormat::Tga)
            .expect("valid cc tga");
        let cc_size = crate::command_map::DEFAULT_COMMAND_MAP_SIZE;
        assert_eq!((cc_img.width(), cc_img.height()), (cc_size, cc_size));

        // #148: PNG levelshot converted to TGA and packaged; .arena auto-generated & escaped.
        let ls_bytes = files
            .get("levelshots/ridge_watch.tga")
            .expect("converted levelshot tga");
        let ls_img = image::load_from_memory_with_format(ls_bytes, image::ImageFormat::Tga)
            .expect("valid levelshot tga");
        assert_eq!((ls_img.width(), ls_img.height()), (16, 16));
        assert!(!files.contains_key("assets/loading.png"));

        let arena = std::str::from_utf8(
            files
                .get("scripts/ridge_watch.arena")
                .expect("auto arena script"),
        )
        .expect("utf8 arena");
        assert!(arena.contains("\"ridge_watch\""), "{arena}");
        assert!(arena.contains("\"Ridge 'Alpha' Watch\""), "{arena}");
        assert!(
            arena.contains("\"Hold the ridge.\\nPush east.\""),
            "{arena}"
        );
        assert!(arena.contains("\"wolfmp wolfsw\""), "{arena}");
        assert!(arena.contains("timelimit\t35"), "{arena}");
        assert!(arena.contains("axisRespawnTime\t22"), "{arena}");
        assert!(arena.contains("alliedRespawnTime\t18"), "{arena}");

        // #142: misc_gltf_prop extracted, stripped from entity_string, col_* compiled, sun merged.
        let egw_text = std::str::from_utf8(&files["maps/ridge_watch.egw"]).expect("utf8 egw");
        let bin = files.get("maps/ridge_watch.egwbin").map(Vec::as_slice);
        let egw = EgwManifest::parse_with_sidecar(egw_text, bin).expect("valid egw");
        assert_eq!(egw.instances.len(), 2);
        assert!(!egw.entity_string.contains("misc_gltf_prop"));
        assert_eq!(egw.collision_brushes.len(), 2);
        assert_eq!(egw.sun.direction, [-0.5, -0.3, -0.81]);
        assert!((egw.sun.color[0] - 1.0).abs() < 1e-4);
        assert_eq!(egw.sun.intensity, 4.0);
        let cm = egw.command_map.as_ref().expect("auto command map in egw");
        assert_eq!(cm.image_path, "levelshots/ridge_watch_cc.tga");
        assert_eq!(cm.world_mins_xy, [-1024.0, -1024.0]);
        assert_eq!(cm.world_maxs_xy, [1024.0, 1024.0]);
    }

    #[test]
    fn rejects_missing_map_prop_missing_levelshot_and_auto_cc_without_tiles() {
        let scratch = Scratch::new("trio-errs");
        let pack_dir = scratch.0.join("bad_trio");
        let out_dir = scratch.0.join("dist");

        // Missing asset referenced by .map misc_gltf_prop.
        let bad_map = "{\n\"classname\" \"worldspawn\"\n}\n\
                       {\n\"classname\" \"misc_gltf_prop\"\n\
                        \"model\" \"models/ghost.glb\"\n\"origin\" \"0 0 0\"\n}\n";
        let manifest = "[pack]\nname = \"bad_trio\"\nversion = 1\n\
                        [world]\nmap = \"bad_trio\"\ntrenchbroom_map = \"maps/bad.map\"\n";
        write_file(&pack_dir.join("maps/bad.map"), bad_map.as_bytes());
        write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
        let err = build_pack(&pack_dir, &out_dir).expect_err("missing map prop must fail");
        assert!(err.to_string().contains("models/ghost.glb"), "{err}");

        // Missing levelshot file.
        let missing_ls = "[pack]\nname = \"bad_trio\"\nversion = 1\n\
                          [world]\nmap = \"bad_trio\"\nlevelshot = \"assets/missing.png\"\n";
        write_file(&pack_dir.join("pack.toml"), missing_ls.as_bytes());
        let err = validate_pack(&pack_dir).expect_err("missing levelshot must fail");
        assert!(err.to_string().contains("missing.png"), "{err}");

        // command_map = "auto" without heightfield tiles.
        let auto_no_tiles = "[pack]\nname = \"bad_trio\"\nversion = 1\n\
                             [world]\nmap = \"bad_trio\"\ncommand_map = \"auto\"\n";
        write_file(&pack_dir.join("pack.toml"), auto_no_tiles.as_bytes());
        let err = validate_pack(&pack_dir).expect_err("auto command_map without tiles must fail");
        assert!(err.to_string().contains("heightfield tile"), "{err}");
    }

    #[test]
    fn builds_auto_sliced_heightmap_scatter_collision_and_multi_tile_preview() {
        use etgold_models::{GlbLimits, GlbScene};
        use image::{DynamicImage, GrayImage, ImageBuffer, ImageFormat, Luma, Rgba, RgbaImage};

        let scratch = Scratch::new("import-scatter");
        let pack_dir = scratch.0.join("pine_valley");
        let out_dir = scratch.0.join("dist");

        // 9x9 16-bit PNG heightmap -> 2x2 grid of 5x5 seamless tiles over [-2048, 2048]^2.
        let side = 9u32;
        let mut hm_samples = Vec::with_capacity((side * side) as usize);
        for y in 0..side {
            for x in 0..side {
                hm_samples.push((y * 2048 + x * 512) as u16);
            }
        }
        let mut hm_png = Vec::new();
        DynamicImage::ImageLuma16(
            ImageBuffer::<Luma<u16>, Vec<u16>>::from_raw(side, side, hm_samples).expect("luma16"),
        )
        .write_to(&mut std::io::Cursor::new(&mut hm_png), ImageFormat::Png)
        .expect("encode heightmap png");

        // 16x16 global RGBA splat image: channel 1 (G) active on north half (y >= 8).
        let mut splat_png = Vec::new();
        RgbaImage::from_fn(16, 16, |_x, y| {
            if y >= 8 {
                Rgba([0, 255, 0, 0])
            } else {
                Rgba([255, 0, 0, 0])
            }
        })
        .write_to(&mut std::io::Cursor::new(&mut splat_png), ImageFormat::Png)
        .expect("encode splat png");

        // 16x16 grayscale density mask: white on east half (x >= 8).
        let mut density_png = Vec::new();
        DynamicImage::ImageLuma8(GrayImage::from_fn(16, 16, |x, _y| {
            Luma([if x >= 8 { 255 } else { 0 }])
        }))
        .write_to(
            &mut std::io::Cursor::new(&mut density_png),
            ImageFormat::Png,
        )
        .expect("encode density png");

        // TrenchBroom map with a worldspawn brush and a player spawn inside the NE quadrant.
        let map_text = r#"
{
"classname" "worldspawn"
{
( 400 400 0 ) ( 400 600 0 ) ( 400 400 128 ) col_concrete 0 0 0 1 1
( 600 400 0 ) ( 600 400 128 ) ( 600 600 0 ) col_concrete 0 0 0 1 1
( 400 400 0 ) ( 400 400 128 ) ( 600 400 0 ) col_concrete 0 0 0 1 1
( 400 600 0 ) ( 600 600 0 ) ( 400 600 128 ) col_concrete 0 0 0 1 1
( 400 400 0 ) ( 600 400 0 ) ( 400 600 0 ) col_concrete 0 0 0 1 1
( 400 400 128 ) ( 400 600 128 ) ( 600 400 128 ) col_concrete 0 0 0 1 1
}
}
{
"classname" "info_player_deathmatch"
"origin" "1024 1024 64"
}
{
"classname" "vehicle_spawn"
"origin" "1536 512 64"
}
"#;

        let manifest = r#"
[pack]
name = "pine_valley"
version = 1

[world]
map = "pine_valley"
trenchbroom_map = "maps/pine_valley.map"

[world.heightmap]
image = "terrain/height.png"
origin_xy = [-2048.0, -2048.0]
world_size = 4096.0
tiles_per_side = 2
min_z = 0.0
max_z = 256.0
splat_image = "terrain/splat.png"
material_layers = ["terrain/dirt", "terrain/grass"]

[[world.scatter]]
name = "ne_pines"
seed = 2026
density_mask = "terrain/forest_mask.png"
splat_channel = 1
min_spacing = 256.0
max_slope_deg = 45.0
clearance = 192.0
scale_range = [0.9, 1.1]

[[world.scatter.props]]
model = "models/pine.glb"
weight = 1.0
"#;

        write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
        write_file(&pack_dir.join("maps/pine_valley.map"), map_text.as_bytes());
        write_file(&pack_dir.join("terrain/height.png"), &hm_png);
        write_file(&pack_dir.join("terrain/splat.png"), &splat_png);
        write_file(&pack_dir.join("terrain/forest_mask.png"), &density_png);
        write_file(
            &pack_dir.join("src/models/pine.glb"),
            &test_prop_with_col_glb("col_wood_trunk"),
        );

        validate_pack(&pack_dir).expect("validate pack");
        let report = build_pack(&pack_dir, &out_dir).expect("build pack");
        let files = read_pk3(&report.pk3);

        // 4 seamless EHF1 tiles and 4 auto-sliced splat TGAs must be packaged.
        for idx in 0..4 {
            assert!(files.contains_key(&format!("maps/pine_valley/tile_{idx}.ehf")));
            assert!(files.contains_key(&format!("maps/pine_valley/splat_{idx}.tga")));
        }
        // Raw source heightmap / splat / scatter mask must NOT be copied into pk3.
        assert!(!files.contains_key("terrain/height.png"));
        assert!(!files.contains_key("terrain/forest_mask.png"));

        let t0 = EgwHeightfieldTileData::decode_ehf(&files["maps/pine_valley/tile_0.ehf"])
            .expect("decode tile 0");
        let t1 = EgwHeightfieldTileData::decode_ehf(&files["maps/pine_valley/tile_1.ehf"])
            .expect("decode tile 1");
        let r = t0.width as usize;
        for j in 0..r {
            assert_eq!(t0.samples[j * r + (r - 1)], t1.samples[j * r]);
        }

        let egw_text = std::str::from_utf8(&files["maps/pine_valley.egw"]).expect("utf8 egw");
        let bin = files.get("maps/pine_valley.egwbin").map(Vec::as_slice);
        let egw = EgwManifest::parse_with_sidecar(egw_text, bin).expect("valid egw");
        assert_eq!(egw.tiles.len(), 4);
        assert!(
            !egw.instances.is_empty(),
            "scatter must populate instances in NE quadrant"
        );
        // 1 worldspawn brush + 1 col_* brush per scattered pine.
        assert_eq!(egw.collision_brushes.len(), 1 + egw.instances.len());

        let world = EgwCollisionWorld::from_manifest(&egw, Vec::new());
        for inst in &egw.instances {
            assert_eq!(inst.model_path, "models/pine.glb");
            let p = Vec3::from_array(inst.origin);
            // Must respect clearance around spawn (1024, 1024), vehicle (1536, 512), and brush.
            let spawn_d = ((p.x - 1024.0).powi(2) + (p.y - 1024.0).powi(2)).sqrt();
            let veh_d = ((p.x - 1536.0).powi(2) + (p.y - 512.0).powi(2)).sqrt();
            assert!(
                spawn_d >= 192.0 - 1e-2,
                "spawn clearance violated: {spawn_d}"
            );
            assert!(veh_d >= 192.0 - 1e-2, "vehicle clearance violated: {veh_d}");
            // Compiled col_* trunk brush must be solid at instance origin + 32 Z.
            assert_ne!(
                world.point_contents(p + Vec3::new(0.0, 0.0, 32.0), 0) & CONTENTS_SOLID,
                0
            );
        }

        // Deterministic rebuild produces byte-identical .pk3.
        let first_pk3 = std::fs::read(&report.pk3).expect("read pk3");
        build_pack(&pack_dir, &out_dir).expect("rebuild pk3");
        assert_eq!(std::fs::read(&report.pk3).expect("reread pk3"), first_pk3);

        // Multi-tile terrain-preview .glb covers full [-2048, 2048]^2 footprint.
        let preview_path = scratch.0.join("preview/pine_valley_terrain.glb");
        crate::build_terrain_preview_for_pack(&pack_dir, &preview_path, Some(5))
            .expect("build terrain preview");
        let glb_bytes = std::fs::read(&preview_path).expect("read preview glb");
        let mut scene =
            GlbScene::from_bytes(&glb_bytes, &GlbLimits::default()).expect("parse preview glb");
        assert_eq!(scene.primitives[0].positions.len(), 4 * 5 * 5);
        scene.convert_to_id_tech_axes();
        let (lo, hi) = scene.bounds().expect("preview bounds");
        assert!((lo.x + 2048.0).abs() < 1e-2);
        assert!((lo.y + 2048.0).abs() < 1e-2);
        assert!((hi.x - 2048.0).abs() < 1e-2);
        assert!((hi.y - 2048.0).abs() < 1e-2);
    }

    #[test]
    fn builds_world_pack_with_bounds_water_skybox_3d_probes_and_cutouts() {
        use etgold_bsp::egw::{EgwHeightfieldCutoutMask, EgwProbeGrid, EgwSkybox3d};
        use etgold_bsp::parse_entities;
        use etgold_physics::{
            CONTENTS_WATER, EgwHeightfieldData, MASK_PLAYERSOLID, MASK_SOLID, STAND_MAXS,
            STAND_MINS,
        };
        use image::{GrayImage, ImageFormat, Luma};

        let scratch = Scratch::new("shared-features");
        let pack_dir = scratch.0.join("bunker_fjord");
        let out_dir = scratch.0.join("dist");

        // TrenchBroom map with:
        // - Enclosed bunker (roof + 4 walls) at [-192..192, -192..192, 0..160]
        // - Interior point light inside the bunker at (0, 0, 80)
        // - func_interior_probe bounding box around the bunker and outdoor neighbor
        // - func_portal_area for interior visibility partitioning
        // - func_terrain_cutout brush punching cells [2..4, 2..4] in tile [0..1024]^2 (128u/cell)
        // - sky_camera entity providing fallback portal_origin for [world.skybox_3d]
        let map_text = r#"
{
"classname" "worldspawn"
"message" "Bunker Fjord"
{
( -192 -192 128 ) ( -192 192 128 ) ( -192 -192 160 ) textures/town_wall/town_c38a 0 0 0 1 1
( 192 -192 128 ) ( 192 -192 160 ) ( 192 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 128 ) ( -192 -192 160 ) ( 192 -192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 192 128 ) ( 192 192 128 ) ( -192 192 160 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 128 ) ( 192 -192 128 ) ( -192 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 160 ) ( -192 192 160 ) ( 192 -192 160 ) textures/town_roof/roof_c02 0 0 0 1 1
}
{
( -192 -192 0 ) ( -192 192 0 ) ( -192 -192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 -192 0 ) ( -160 -192 128 ) ( -160 192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 0 ) ( -192 -192 128 ) ( -160 -192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 192 0 ) ( -160 192 0 ) ( -192 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 0 ) ( -160 -192 0 ) ( -192 192 0 ) textures/common/caulk 0 0 0 1 1
( -192 -192 128 ) ( -192 192 128 ) ( -160 -192 128 ) textures/common/caulk 0 0 0 1 1
}
{
( 160 -192 0 ) ( 160 192 0 ) ( 160 -192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( 192 -192 0 ) ( 192 -192 128 ) ( 192 192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 -192 0 ) ( 160 -192 128 ) ( 192 -192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 192 0 ) ( 192 192 0 ) ( 160 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 -192 0 ) ( 192 -192 0 ) ( 160 192 0 ) textures/common/caulk 0 0 0 1 1
( 160 -192 128 ) ( 160 192 128 ) ( 192 -192 128 ) textures/common/caulk 0 0 0 1 1
}
{
( -160 -192 0 ) ( -160 -160 0 ) ( -160 -192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 -192 0 ) ( 160 -192 128 ) ( 160 -160 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 -192 0 ) ( -160 -192 128 ) ( 160 -192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 -160 0 ) ( 160 -160 0 ) ( -160 -160 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 -192 0 ) ( 160 -192 0 ) ( -160 -160 0 ) textures/common/caulk 0 0 0 1 1
( -160 -192 128 ) ( -160 -160 128 ) ( 160 -192 128 ) textures/common/caulk 0 0 0 1 1
}
{
( -160 160 0 ) ( -160 192 0 ) ( -160 160 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 160 0 ) ( 160 160 128 ) ( 160 192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 160 0 ) ( -160 160 128 ) ( 160 160 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 192 0 ) ( 160 192 0 ) ( -160 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 160 0 ) ( 160 160 0 ) ( -160 192 0 ) textures/common/caulk 0 0 0 1 1
( -160 160 128 ) ( -160 192 128 ) ( 160 160 128 ) textures/common/caulk 0 0 0 1 1
}
}
{
"classname" "light"
"origin" "0 0 80"
"light" "300"
"_color" "1.0 0.8 0.4"
}
{
"classname" "func_interior_probe"
{
( -512 -512 0 ) ( -512 512 0 ) ( -512 -512 256 ) textures/common/trigger 0 0 0 1 1
( 512 -512 0 ) ( 512 -512 256 ) ( 512 512 0 ) textures/common/trigger 0 0 0 1 1
( -512 -512 0 ) ( -512 -512 256 ) ( 512 -512 0 ) textures/common/trigger 0 0 0 1 1
( -512 512 0 ) ( 512 512 0 ) ( -512 512 256 ) textures/common/trigger 0 0 0 1 1
( -512 -512 0 ) ( 512 -512 0 ) ( -512 512 0 ) textures/common/trigger 0 0 0 1 1
( -512 -512 256 ) ( -512 512 256 ) ( 512 -512 256 ) textures/common/trigger 0 0 0 1 1
}
}
{
"classname" "func_portal_area"
"area_id" "0"
{
( -192 -192 0 ) ( -192 192 0 ) ( -192 -192 160 ) textures/common/trigger 0 0 0 1 1
( 192 -192 0 ) ( 192 -192 160 ) ( 192 192 0 ) textures/common/trigger 0 0 0 1 1
( -192 -192 0 ) ( -192 -192 160 ) ( 192 -192 0 ) textures/common/trigger 0 0 0 1 1
( -192 192 0 ) ( 192 192 0 ) ( -192 192 160 ) textures/common/trigger 0 0 0 1 1
( -192 -192 0 ) ( 192 -192 0 ) ( -192 192 0 ) textures/common/trigger 0 0 0 1 1
( -192 -192 160 ) ( -192 192 160 ) ( 192 -192 160 ) textures/common/trigger 0 0 0 1 1
}
}
{
"classname" "func_terrain_cutout"
{
( -256 -256 -32 ) ( -256 0 -32 ) ( -256 -256 64 ) textures/common/trigger 0 0 0 1 1
( 0 -256 -32 ) ( 0 -256 64 ) ( 0 0 -32 ) textures/common/trigger 0 0 0 1 1
( -256 -256 -32 ) ( -256 -256 64 ) ( 0 -256 -32 ) textures/common/trigger 0 0 0 1 1
( -256 0 -32 ) ( 0 0 -32 ) ( -256 0 64 ) textures/common/trigger 0 0 0 1 1
( -256 -256 -32 ) ( 0 -256 -32 ) ( -256 0 -32 ) textures/common/trigger 0 0 0 1 1
( -256 -256 64 ) ( -256 0 64 ) ( 0 -256 64 ) textures/common/trigger 0 0 0 1 1
}
}
{
"classname" "sky_camera"
"origin" "64 -32 16"
"scale" "16"
}
{
"classname" "info_player_deathmatch"
"origin" "384 384 32"
}
"#;

        // 8x8 tile cutout PNG punching cell (7, 7) (world [768..1024] x [768..1024]).
        let mut cutout_png = Vec::new();
        let mut cutout_img = GrayImage::from_pixel(8, 8, Luma([255u8]));
        cutout_img.put_pixel(7, 7, Luma([0u8]));
        cutout_img
            .write_to(&mut std::io::Cursor::new(&mut cutout_png), ImageFormat::Png)
            .expect("encode cutout png");

        let manifest = r#"
[pack]
name = "bunker_fjord"
version = 1

[world]
map = "bunker_fjord"
trenchbroom_map = "maps/bunker_fjord.map"

[world.bounds]
mode = "clip_wall"
inset = 128.0

[world.skybox_3d]
model = "models/bunker_fjord/vista.glb"
scale = 0.0625
clip_near = 1.0
clip_far = 12000.0

[world.skybox_3d.fog]
color = [0.5, 0.6, 0.7]
near = 300.0
far = 4000.0

[[world.water]]
name = "fjord_bay"
mins_xy = [256.0, -512.0]
maxs_xy = [896.0, 256.0]
water_z = 32.0
bottom_z = -64.0
shader = "textures/liquids_sd/siwa_water"
fog_color = [0.05, 0.22, 0.28]
fog_density = 0.003

[[world.tiles]]
origin_xy = [-1024.0, -1024.0]
tile_size = 2048.0
flat_height = 0.0
resolution = 9
min_z = -64.0
max_z = 256.0
cutout_mask = "terrain/tile_0_cutout.png"
"#;

        write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
        write_file(&pack_dir.join("maps/bunker_fjord.map"), map_text.as_bytes());
        write_file(&pack_dir.join("terrain/tile_0_cutout.png"), &cutout_png);
        // Vista GLB even includes a col_* node to verify it is packaged visual-only (0 brushes).
        write_file(
            &pack_dir.join("src/models/bunker_fjord/vista.glb"),
            &test_prop_with_col_glb("col_vista_ignored"),
        );

        validate_pack(&pack_dir).expect("validate pack");
        let report = build_pack(&pack_dir, &out_dir).expect("build pack");
        let files = read_pk3(&report.pk3);

        for required in [
            "maps/bunker_fjord.egw",
            "maps/bunker_fjord.egwsurf",
            "maps/bunker_fjord.egwsky",
            "maps/bunker_fjord/probes.epv1",
            "maps/bunker_fjord/tile_0.ehf",
            "maps/bunker_fjord/tile_0.ecm1",
            "models/bunker_fjord/vista.glb",
        ] {
            assert!(files.contains_key(required), "missing entry {required}");
        }
        assert!(!files.contains_key("terrain/tile_0_cutout.png"));

        let egw = EgwManifest::parse_with_sidecar(
            std::str::from_utf8(&files["maps/bunker_fjord.egw"]).expect("utf8 egw"),
            files.get("maps/bunker_fjord.egwbin").map(Vec::as_slice),
        )
        .expect("parse egw");

        // 5 bunker brushes + 1 water volume brush + 4 bounds clip walls = 10 brushes;
        // vista.glb col_* contributed 0 brushes, volume marker entities created 0 inline models.
        assert_eq!(egw.collision_brushes.len(), 10);
        assert!(egw.inline_models.is_empty());
        assert_eq!(egw.portal_areas.len(), 1);
        assert_eq!(egw.portal_areas[0].area_id, 0);

        // #150 worldspawn bounds keys + #152 waterfogvars present.
        let ents = parse_entities(&egw.entity_string).expect("parse entities");
        let ws = ents
            .iter()
            .find(|e| e.classname() == Some("worldspawn"))
            .expect("worldspawn");
        assert_eq!(
            ws.get(crate::bounds::WORLDSPAWN_BOUNDS_MODE_KEY),
            Some("clip_wall")
        );
        assert_eq!(
            ws.get(crate::bounds::WORLDSPAWN_BOUNDS_MINS_KEY),
            Some("-896 -896")
        );
        assert_eq!(
            ws.get(crate::bounds::WORLDSPAWN_BOUNDS_MAXS_KEY),
            Some("896 896")
        );
        assert!(
            ws.get("waterfogvars")
                .is_some_and(|v| v.starts_with("0.003000 0.0500 0.2200 0.2800"))
        );

        // #152 water face present in .egwsurf and points to the CONTENTS_WATER brush.
        let surf = EgwSurfaceTable::parse(
            std::str::from_utf8(&files["maps/bunker_fjord.egwsurf"]).expect("utf8 egwsurf"),
        )
        .expect("parse egwsurf");
        let water_face = surf
            .faces
            .iter()
            .find(|f| f.shader == "textures/liquids_sd/siwa_water")
            .expect("water face in egwsurf");
        assert_ne!(
            egw.collision_brushes[water_face.brush as usize].contents & CONTENTS_WATER,
            0
        );

        // #147 .egwsky companion merged sky_camera portal_origin + pack.toml settings.
        let sky = EgwSkybox3d::parse(
            std::str::from_utf8(&files["maps/bunker_fjord.egwsky"]).expect("utf8 egwsky"),
        )
        .expect("parse egwsky");
        assert_eq!(sky.model, "models/bunker_fjord/vista.glb");
        assert!((sky.scale - 0.0625).abs() < 1e-6);
        assert_eq!(sky.portal_origin, [64.0, -32.0, 16.0]);
        assert_eq!(sky.clip_near, Some(1.0));
        assert_eq!(sky.clip_far, Some(12_000.0));
        assert!(sky.fog.is_some());

        // #154 EPV1 probe grid referenced by manifest.probe_volume distinguishes indoor/outdoor.
        let pv = egw.probe_volume.as_ref().expect("probe_volume");
        assert_eq!(
            pv.probe_data_path.as_deref(),
            Some("maps/bunker_fjord/probes.epv1")
        );
        let probes = EgwProbeGrid::decode_epv1(&files["maps/bunker_fjord/probes.epv1"])
            .expect("decode EPV1");
        let indoor = probes.sample(Vec3::new(0.0, 0.0, 48.0));
        let outdoor = probes.sample(Vec3::new(400.0, 400.0, 48.0));
        assert!(indoor.sky_visibility < 0.2, "indoor={indoor:?}");
        assert!(outdoor.sky_visibility > 0.8, "outdoor={outdoor:?}");
        assert!(indoor.irradiance[0] > 0.3, "indoor light={indoor:?}");

        // #154 ECM1 cutout mask combines TrenchBroom brush cutout + tile PNG cutout.
        let cutout = EgwHeightfieldCutoutMask::decode_ecm1(&files["maps/bunker_fjord/tile_0.ecm1"])
            .expect("decode ECM1");
        // Tile [-1024..1024]^2 with 8x8 cells -> 256u/cell:
        // TrenchBroom cutout [-256..0]^2 stamps cell (3, 3); PNG stamps cell (7, 7).
        assert!(cutout.is_cell_cutout(3, 3));
        assert!(cutout.is_cell_cutout(7, 7));
        assert!(!cutout.is_cell_cutout(0, 0));

        // Full physics check: bounds block exit, water reports CONTENTS_WATER, cutout lets traces
        // pass cleanly through cell (3, 3) while solid cell (0, 0) stops vertical traces.
        let tile_data = EgwHeightfieldTileData::decode_ehf(&files["maps/bunker_fjord/tile_0.ehf"])
            .expect("decode EHF1");
        let hf = EgwHeightfieldData::new(egw.tiles[0].clone(), tile_data)
            .with_ecm1_cutout(&files["maps/bunker_fjord/tile_0.ecm1"]);
        let world = EgwCollisionWorld::from_manifest(&egw, vec![hf]);

        // Bounds clip wall blocks player trying to walk past +896.
        let exit_trace = world.box_trace(
            Vec3::new(700.0, 0.0, 128.0),
            Vec3::new(1000.0, 0.0, 128.0),
            STAND_MINS,
            STAND_MAXS,
            0,
            MASK_PLAYERSOLID,
        );
        assert!(exit_trace.fraction < 1.0);

        // Water volume reports CONTENTS_WATER below water_z=32 and dry above.
        assert_ne!(
            world.point_contents(Vec3::new(500.0, 0.0, 16.0), 0) & CONTENTS_WATER,
            0
        );
        assert_eq!(
            world.point_contents(Vec3::new(500.0, 0.0, 64.0), 0) & CONTENTS_WATER,
            0
        );

        // Cutout cell (3, 3) centered at (-128, -128) allows vertical trace straight through z=0.
        let cutout_trace = world.box_trace(
            Vec3::new(-128.0, -128.0, 64.0),
            Vec3::new(-128.0, -128.0, -48.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert_eq!(cutout_trace.fraction, 1.0);

        // Solid cell (0, 0) at (-800, -800) (well inside clip walls) stops vertical trace at z=0.
        let solid_trace = world.box_trace(
            Vec3::new(-800.0, -800.0, 64.0),
            Vec3::new(-800.0, -800.0, -48.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert!(solid_trace.fraction > 0.4 && solid_trace.fraction < 0.7);

        // Deterministic rebuild produces byte-identical .pk3.
        let first_pk3 = std::fs::read(&report.pk3).expect("read pk3");
        build_pack(&pack_dir, &out_dir).expect("rebuild pk3");
        assert_eq!(std::fs::read(&report.pk3).expect("reread pk3"), first_pk3);
    }

    #[test]
    fn custom_vehicle_definitions_are_discovered_validated_and_packaged_deterministically() {
        let scratch = Scratch::new("custom_vehicles");
        let pack_dir = scratch.0.join("pack");
        let out_dir = scratch.0.join("dist");

        let jeep_toml = r#"
schema_version = 1
name = "willys_jeep"
display_name = "Willys MB Jeep"
class = "wheeled"

[hull]
mins = [-68.0, -34.0, 0.0]
maxs = [68.0, 34.0, 56.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
collision_boxes = [
    { mins = [-64.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0] },
]

[handling]
max_forward_speed = 540.0
max_reverse_speed = 180.0
acceleration = 380.0
brake_decel = 520.0
rolling_drag = 1.1
lateral_grip = 9.5
turn_rate_deg_per_sec = 92.0
max_steer_angle_deg = 38.0
wheel_radius = 14.0
step_height = 20.0
max_climb_deg = 34.0

[suspension]
probes = [[48.0, 28.0], [48.0, -28.0], [-48.0, 28.0], [-48.0, -28.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 12.0

[health]
max_health = 180
default_respawn_ms = 20000

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 14.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
pitch_min_deg = -45.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 58.0, 0.0]

[render]
model_lod0 = "models/vehicles/willys_jeep_lod0.glb"
model_lod1 = "models/vehicles/willys_jeep_lod1.glb"
hull_node = "hull"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]
"#;

        let map_text = r#"{
"classname" "worldspawn"
"message" "Jeep Valley"
}
{
"classname" "vehicle_spawn"
"origin" "128 0 16"
"vehicle_type" "willys_jeep"
"team" "allies"
}
{
"classname" "info_player_deathmatch"
"origin" "0 0 32"
}
"#;

        let manifest = r#"
[pack]
name = "jeep_valley"
version = 1

[world]
map = "jeep_valley"
trenchbroom_map = "maps/jeep_valley.map"
include_vehicles = true

[[world.vehicles]]
definition = "vehicles/willys_jeep.vehicle.toml"

[[world.tiles]]
origin_xy = [-1024.0, -1024.0]
tile_size = 2048.0
flat_height = 0.0
resolution = 3
"#;

        let jeep_glb = crate::vehicles::build_truck_glb(false).expect("build jeep proxy glb");
        let jeep_lod1_glb = crate::vehicles::build_truck_glb(true).expect("build jeep lod1 glb");

        write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
        write_file(&pack_dir.join("maps/jeep_valley.map"), map_text.as_bytes());
        write_file(
            &pack_dir.join("vehicles/willys_jeep.vehicle.toml"),
            jeep_toml.as_bytes(),
        );
        write_file(
            &pack_dir.join("src/models/vehicles/willys_jeep_lod0.glb"),
            &jeep_glb,
        );
        write_file(
            &pack_dir.join("src/models/vehicles/willys_jeep_lod1.glb"),
            &jeep_lod1_glb,
        );

        validate_pack(&pack_dir).expect("validate pack with custom vehicle");
        let report = build_pack(&pack_dir, &out_dir).expect("build pack with custom vehicle");
        let files = read_pk3(&report.pk3);

        for required in [
            "vehicles/willys_jeep.vehicle.toml",
            "vehicles/tank.vehicle.toml",
            "vehicles/transport_truck.vehicle.toml",
            "models/vehicles/willys_jeep_lod0.glb",
            "models/vehicles/willys_jeep_lod1.glb",
        ] {
            assert!(files.contains_key(required), "missing entry {required}");
        }

        let packaged_toml =
            std::str::from_utf8(&files["vehicles/willys_jeep.vehicle.toml"]).expect("utf8 toml");
        let parsed = etgold_physics::vehicle::VehicleDefinition::parse_toml(packaged_toml)
            .expect("packaged custom vehicle parses cleanly");
        assert_eq!(parsed.name, "willys_jeep");

        // Missing LOD0 model must fail validation.
        std::fs::remove_file(pack_dir.join("src/models/vehicles/willys_jeep_lod0.glb"))
            .expect("remove lod0");
        let err = validate_pack(&pack_dir).expect_err("missing vehicle model must fail");
        assert!(
            err.to_string().contains("willys_jeep_lod0.glb"),
            "unexpected error: {err}"
        );

        // Restore LOD0, then break collision_boxes out of hull envelope -> must fail validation.
        write_file(
            &pack_dir.join("src/models/vehicles/willys_jeep_lod0.glb"),
            &jeep_glb,
        );
        let bad_box_toml = jeep_toml.replace(
            "mins = [-64.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0]",
            "mins = [-400.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0]",
        );
        write_file(
            &pack_dir.join("vehicles/willys_jeep.vehicle.toml"),
            bad_box_toml.as_bytes(),
        );
        let box_err = validate_pack(&pack_dir).expect_err("oob collision box must fail");
        assert!(
            box_err.to_string().contains("collision_boxes"),
            "unexpected error: {box_err}"
        );
    }
}
