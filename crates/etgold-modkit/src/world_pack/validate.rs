use std::collections::HashSet;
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
const SOUND_EXTS: &[&str] = &["wav", "ogg"];
const OBJECTIVE_MODEL_EXTS: &[&str] = &[".glb", ".gltf", ".md3", ".mdc"];
const MAX_SHADER_SCRIPT_BYTES: u64 = 4 << 20;
const MAX_SPEAKER_SCRIPT_BYTES: u64 = 4 << 20;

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

fn contents_has_sound(contents: &Contents, path: &str) -> bool {
    if contents.contains_ci(path) {
        return true;
    }
    Path::new(path).extension().is_none()
        && SOUND_EXTS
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

    for (idx, mat) in world.materials.iter().enumerate() {
        for (field, opt) in [
            ("ktx2_path", &mat.ktx2_path),
            ("normal_ktx2_path", &mat.normal_ktx2_path),
            ("normal_fallback_path", &mat.normal_fallback_path),
            ("orm_ktx2_path", &mat.orm_ktx2_path),
            ("orm_fallback_path", &mat.orm_fallback_path),
        ] {
            if let Some(path) = opt {
                let label = format!("[[world.materials]] #{} ({}) {field}", idx + 1, mat.name);
                let found = is_allowed_stock_path(path, &world.allow_stock_paths)
                    || contents_has_texture(contents, path);
                check_packaged_or_stock(pack_dir, &label, path, contents, found)?;
            }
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

const OBJECTIVE_VO_KEYS: &[&str] = &[
    "vo_built_axis",
    "vo_built_allies",
    "vo_destroyed_axis",
    "vo_destroyed_allies",
    "vo_stolen_axis",
    "vo_stolen_allies",
    "vo_returned_axis",
    "vo_returned_allies",
    "vo_secured_axis",
    "vo_secured_allies",
    "vo_complete_axis",
    "vo_complete_allies",
];

fn validate_objective_model_ref(
    pack_dir: &Path,
    world: &WorldSpec,
    label: &str,
    raw: &str,
    contents: &Contents,
) -> Result<(), ModkitError> {
    let path = raw.replace('\\', "/");
    crate::manifest::check_pk3_path(&path)
        .map_err(|m| ModkitError::Content(format!("{label}: {m}")))?;
    let lower = path.to_ascii_lowercase();
    if !OBJECTIVE_MODEL_EXTS.iter().any(|ext| lower.ends_with(ext)) {
        return Err(ModkitError::Content(format!(
            "{label} '{path}' must end in .glb, .gltf, .md3, or .mdc"
        )));
    }
    let stock_ok = is_allowed_stock_model(&path, world);
    check_packaged_or_stock(pack_dir, label, &path, contents, stock_ok)
}

fn validate_objective_vo_refs(
    pack_dir: &Path,
    world: &WorldSpec,
    classname: &str,
    obj_id: &str,
    ent: &BspEntity,
    contents: &Contents,
) -> Result<(), ModkitError> {
    for key in OBJECTIVE_VO_KEYS {
        let Some(raw) = ent.get(key).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("silent") {
            continue;
        }
        let path = raw.replace('\\', "/");
        let lower = path.to_ascii_lowercase();
        let has_sound_ext = SOUND_EXTS
            .iter()
            .any(|ext| lower.ends_with(&format!(".{ext}")));
        if !path.contains('/') && !has_sound_ext {
            // Bare sound script name (e.g. `allies_hq_objective_destroyed`) resolved via `.sounds`.
            continue;
        }
        let label = format!("{classname} '{obj_id}' {key}");
        crate::manifest::check_pk3_path(&path)
            .map_err(|m| ModkitError::Content(format!("{label}: {m}")))?;
        let found = is_allowed_stock_path(&path, &world.allow_stock_paths)
            || contents_has_sound(contents, &path);
        check_packaged_or_stock(pack_dir, &label, &path, contents, found)?;
    }
    Ok(())
}

/// Validates `egw_objective` / `egw_carryable` model paths, `requires_objectives` references,
/// custom VO sound paths, `target_speaker` `noise` audio paths, and `sound/maps/<map>.sps`
/// speaker script references against packaged assets and stock allowlists.
pub(super) fn validate_entity_and_audio_refs(
    pack_dir: &Path,
    world: &WorldSpec,
    entities: &[BspEntity],
    contents: &Contents,
) -> Result<(), ModkitError> {
    let mut defined_objectives: HashSet<String> = HashSet::new();
    let mut defined_flags: HashSet<String> = HashSet::new();
    for ent in entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let declares_objective = classname.eq_ignore_ascii_case("egw_objective")
            || classname.eq_ignore_ascii_case("egw_carryable")
            || classname.eq_ignore_ascii_case("egw_dropoff_zone");
        if declares_objective
            && let Some(id) = ent
                .get("objective_id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            defined_objectives.insert(id.to_owned());
        }
        if (classname.eq_ignore_ascii_case("egw_capture_flag")
            || classname.eq_ignore_ascii_case("team_WOLF_checkpoint"))
            && let Some(id) = ent
                .get("flag_id")
                .or_else(|| ent.get("objective_id"))
                .or_else(|| ent.get("targetname"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            defined_flags.insert(id.to_owned());
        }
    }

    let mut speaker_idx = 0usize;
    for ent in entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let is_obj = classname.eq_ignore_ascii_case("egw_objective");
        let is_carry = classname.eq_ignore_ascii_case("egw_carryable");
        let is_dropoff = classname.eq_ignore_ascii_case("egw_dropoff_zone");
        let is_flag = classname.eq_ignore_ascii_case("egw_capture_flag")
            || classname.eq_ignore_ascii_case("team_WOLF_checkpoint");
        if is_obj {
            let obj_id = ent
                .get("objective_id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("<unnamed>");
            for key in ["model_built", "model_unbuilt", "model_destroyed"] {
                let Some(raw) = ent.get(key).map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let label = format!("egw_objective '{obj_id}' {key}");
                validate_objective_model_ref(pack_dir, world, &label, raw, contents)?;
            }
            validate_objective_vo_refs(pack_dir, world, classname, obj_id, ent, contents)?;
        } else if is_carry {
            let obj_id = ent
                .get("objective_id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("<unnamed>");
            if let Some(raw) = ent.get("model").map(str::trim).filter(|s| !s.is_empty()) {
                let label = format!("egw_carryable '{obj_id}' model");
                validate_objective_model_ref(pack_dir, world, &label, raw, contents)?;
            }
            validate_objective_vo_refs(pack_dir, world, classname, obj_id, ent, contents)?;
        } else if is_dropoff {
            let obj_id = ent
                .get("objective_id")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("<unnamed>");
            validate_objective_vo_refs(pack_dir, world, classname, obj_id, ent, contents)?;
        } else if is_flag {
            let flag_id = ent
                .get("flag_id")
                .or_else(|| ent.get("objective_id"))
                .or_else(|| ent.get("targetname"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("<unnamed>");
            for key in ["model_axis", "model_allies", "model_neutral"] {
                let Some(raw) = ent.get(key).map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let label = format!("{classname} '{flag_id}' {key}");
                validate_objective_model_ref(pack_dir, world, &label, raw, contents)?;
            }
            if let Some(raw_locks) = ent
                .get("lock_on_objectives")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                for req in raw_locks
                    .split([',', ';', ' ', '\t', '\r', '\n'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !defined_objectives.contains(req) {
                        return Err(ModkitError::Content(format!(
                            "{classname} '{flag_id}' lock_on_objectives references unknown objective_id '{req}'"
                        )));
                    }
                }
            }
        } else if classname.eq_ignore_ascii_case("target_speaker") {
            speaker_idx += 1;
            let Some(raw) = ent.get("noise").map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if raw.starts_with('*') || raw.eq_ignore_ascii_case("nosound") {
                continue;
            }
            let path = raw.replace('\\', "/");
            let label = format!("target_speaker #{speaker_idx} noise");
            crate::manifest::check_pk3_path(&path)
                .map_err(|m| ModkitError::Content(format!("{label}: {m}")))?;
            let found = is_allowed_stock_path(&path, &world.allow_stock_paths)
                || contents_has_sound(contents, &path);
            check_packaged_or_stock(pack_dir, &label, &path, contents, found)?;
        }

        if let Some(raw_reqs) = ent
            .get("requires_objectives")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let own_id = (is_obj || is_carry || is_dropoff)
                .then(|| ent.get("objective_id").map(str::trim))
                .flatten();
            let ent_label = match own_id {
                Some(id) if !id.is_empty() => format!("{classname} '{id}'"),
                _ => classname.to_owned(),
            };
            for req in raw_reqs
                .split([',', ';', ' ', '\t', '\r', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if own_id == Some(req) {
                    return Err(ModkitError::Content(format!(
                        "{ent_label} requires_objectives cannot reference itself ('{req}')"
                    )));
                }
                if !defined_objectives.contains(req) {
                    return Err(ModkitError::Content(format!(
                        "{ent_label} requires_objectives references unknown objective_id '{req}'"
                    )));
                }
            }
        }

        if !is_flag
            && let Some(flag_ref) = ent.get("flag_id").map(str::trim).filter(|s| !s.is_empty())
            && !defined_flags.contains(flag_ref)
        {
            return Err(ModkitError::Content(format!(
                "{classname} flag_id references unknown capture flag '{flag_ref}'"
            )));
        }
    }

    let sps_path = format!("sound/maps/{}.sps", world.map);
    if let Some((_, source)) = contents
        .files
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(&sps_path))
    {
        validate_speaker_script(pack_dir, world, &sps_path, source, contents)?;
    }

    Ok(())
}

fn validate_speaker_script(
    pack_dir: &Path,
    world: &WorldSpec,
    sps_path: &str,
    source: &EntrySource,
    contents: &Contents,
) -> Result<(), ModkitError> {
    let bytes = match source {
        EntrySource::Bytes(b) => {
            if (b.len() as u64) > MAX_SPEAKER_SCRIPT_BYTES {
                return Err(ModkitError::Content(format!(
                    "{sps_path} is {} bytes, over the {MAX_SPEAKER_SCRIPT_BYTES}-byte limit",
                    b.len()
                )));
            }
            b.clone()
        }
        EntrySource::File(disk) => read_bounded_file(disk, MAX_SPEAKER_SCRIPT_BYTES)?,
    };
    let text = String::from_utf8(bytes)
        .map_err(|e| ModkitError::Content(format!("{sps_path} is not valid UTF-8: {e}")))?;
    let noises =
        parse_sps_noises(&text).map_err(|e| ModkitError::Content(format!("{sps_path}: {e}")))?;
    for (idx, raw) in noises.into_iter().enumerate() {
        let trimmed = raw.trim();
        let label = format!("{sps_path} speakerDef #{} noise", idx + 1);
        if trimmed.is_empty() {
            return Err(ModkitError::Content(format!("{label} is missing or empty")));
        }
        if trimmed.starts_with('*') || trimmed.eq_ignore_ascii_case("nosound") {
            continue;
        }
        let path = trimmed.replace('\\', "/");
        crate::manifest::check_pk3_path(&path)
            .map_err(|m| ModkitError::Content(format!("{label}: {m}")))?;
        let found = is_allowed_stock_path(&path, &world.allow_stock_paths)
            || contents_has_sound(contents, &path);
        check_packaged_or_stock(pack_dir, &label, &path, contents, found)?;
    }
    Ok(())
}

fn tokenize_sps(text: &str) -> Result<Vec<String>, String> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err("unterminated block comment".to_owned());
            }
            continue;
        }
        if b == b'{' || b == b'}' {
            tokens.push((b as char).to_string());
            i += 1;
            continue;
        }
        if b == b'"' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            if i >= bytes.len() {
                return Err("unterminated quoted string".to_owned());
            }
            tokens.push(text[start..i].to_owned());
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() {
            let c = bytes[i];
            if c.is_ascii_whitespace()
                || c == b'{'
                || c == b'}'
                || c == b'"'
                || (c == b'/' && matches!(bytes.get(i + 1), Some(b'/' | b'*')))
            {
                break;
            }
            i += 1;
        }
        tokens.push(text[start..i].to_owned());
    }
    Ok(tokens)
}

fn parse_sps_noises(text: &str) -> Result<Vec<String>, String> {
    let tokens = tokenize_sps(text)?;
    let mut it = tokens.iter().map(String::as_str);
    if !it
        .next()
        .is_some_and(|t| t.eq_ignore_ascii_case("speakerScript"))
    {
        return Err("expected 'speakerScript'".to_owned());
    }
    if it.next() != Some("{") {
        return Err("expected '{' after 'speakerScript'".to_owned());
    }
    let mut noises = Vec::new();
    loop {
        match it.next() {
            None => return Err("unexpected end of file (missing closing '}')".to_owned()),
            Some("}") => break,
            Some(t) if t.eq_ignore_ascii_case("speakerDef") => {
                noises.push(parse_sps_speaker_def_noise(&mut it)?);
            }
            Some(other) => return Err(format!("unknown token '{other}' in speakerScript")),
        }
    }
    Ok(noises)
}

fn parse_sps_speaker_def_noise<'a>(
    it: &mut impl Iterator<Item = &'a str>,
) -> Result<String, String> {
    if it.next() != Some("{") {
        return Err("expected '{' after 'speakerDef'".to_owned());
    }
    let mut noise = String::new();
    loop {
        match it.next() {
            None => return Err("unexpected end of file in speakerDef".to_owned()),
            Some("}") => break,
            Some(key) => match key.to_ascii_lowercase().as_str() {
                "noise" => {
                    noise = it
                        .next()
                        .ok_or_else(|| "expected sound filename after 'noise'".to_owned())?
                        .to_owned();
                }
                "targetname" => {
                    it.next()
                        .ok_or_else(|| "expected value after 'targetname'".to_owned())?;
                }
                "origin" => {
                    for _ in 0..3 {
                        let ok = it
                            .next()
                            .and_then(|s| s.parse::<f32>().ok())
                            .is_some_and(f32::is_finite);
                        if !ok {
                            return Err("expected 3 numeric coordinates after 'origin'".to_owned());
                        }
                    }
                }
                "looped" => {
                    let val = it
                        .next()
                        .ok_or_else(|| "expected value after 'looped'".to_owned())?;
                    if !matches!(val.to_ascii_lowercase().as_str(), "no" | "on" | "off") {
                        return Err(format!("unknown looped value '{val}'"));
                    }
                }
                "broadcast" => {
                    let val = it
                        .next()
                        .ok_or_else(|| "expected value after 'broadcast'".to_owned())?;
                    if !matches!(val.to_ascii_lowercase().as_str(), "no" | "global" | "nopvs") {
                        return Err(format!("unknown broadcast value '{val}'"));
                    }
                }
                "wait" | "random" | "volume" | "range" => {
                    let ok = it
                        .next()
                        .and_then(|s| s.parse::<f32>().ok())
                        .is_some_and(f32::is_finite);
                    if !ok {
                        return Err(format!("expected numeric value after '{key}'"));
                    }
                }
                other => return Err(format!("unknown speakerDef token '{other}'")),
            },
        }
    }
    Ok(noise)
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
