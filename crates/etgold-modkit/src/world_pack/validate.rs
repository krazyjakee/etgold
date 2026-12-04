use std::fs;
use std::io::Cursor;
use std::path::{Component, Path, PathBuf};

use etgold_bsp::{BspEntity, EgwInstance};
use image::{ImageReader, RgbaImage};

use crate::manifest::WorldSpec;
use crate::terrain_import::read_bounded_file;
use crate::world::WorldspawnMetadata;
use crate::{Contents, EntrySource, ModkitError, SOURCE_DIR};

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
pub(super) const MAX_WORLD_SOURCE_BYTES: u64 = 64 << 20;
const MAX_WORLD_IMAGE_DIM: u32 = 4096;
const MAX_WORLD_IMAGE_ALLOC: u64 = 64 << 20;
const TEXTURE_EXTS: &[&str] = &["tga", "png", "jpg", "jpeg", "dds", "ktx2"];
const MAX_SHADER_SCRIPT_BYTES: u64 = 4 << 20;

fn is_blender_source_ext(ext: &str) -> bool {
    ext.strip_prefix("blend")
        .is_some_and(|rest| rest.is_empty() || rest.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn is_excluded_world_src_ext(ext: &str) -> bool {
    ext == "gltf" || is_blender_source_ext(ext)
}

pub(super) fn clean_pack_path(pack_dir: &Path, rel: &Path) -> PathBuf {
    let mut out = pack_dir.to_path_buf();
    for c in rel.components() {
        if let Component::Normal(part) = c {
            out.push(part);
        }
    }
    out
}

pub(super) fn src_vfs_lower(path: &Path, src_root: &Path) -> Option<String> {
    let rel = path.strip_prefix(src_root).ok()?;
    let parts = rel
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join("/").to_ascii_lowercase())
}

pub(super) fn is_allowed_stock_path(vfs_path: &str, allow_stock_paths: &[String]) -> bool {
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

pub(super) fn check_packaged_or_stock(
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

fn contents_has_texture(contents: &Contents, path: &str) -> bool {
    contents.contains_ci(path)
        || TEXTURE_EXTS
            .iter()
            .any(|ext| contents.contains_ci(&format!("{path}.{ext}")))
}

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

pub(super) fn decode_bounded_image(bytes: &[u8], path: &Path) -> Result<RgbaImage, ModkitError> {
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

pub(super) fn validate_world_asset_refs(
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

/// Validates every asset path and packaged `.glb` referenced by custom `.vehicle.toml` definitions.
pub(super) fn validate_custom_vehicle_assets(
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
pub(super) fn warn_unknown_vehicle_spawns(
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
