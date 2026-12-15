//! Original glTF 2.0 (`.glb`) vehicle model generators for ETGold Native drivable vehicles.
//!
//! Produces 100% original, self-contained binary glTF 2.0 assets (LOD0 + LOD1) with named
//! articulation hierarchy nodes (`hull`, `turret`, `barrel`, `top_mg_mount`, `tread_left`,
//! `tread_right`, `wheel_fl..rr`) and `tag_seat_*` / `tag_muzzle_*` attachment nodes matching
//! [`etgold_physics::TANK_SPEC`] and [`etgold_physics::TRANSPORT_TRUCK_SPEC`].
//!
//! Geometry is authored in id Tech 3 Z-up (`+X` forward, `+Y` left, `+Z` up) and converted at
//! emission to glTF 2.0 `+Y` up via `(x, y, z) -> (x, z, -y)` so [`etgold_models::GlbScene`]
//! round-trips every vertex and tag back to exact id Tech 3 axes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use etgold_models::{GlbLimits, GlbScene};
use etgold_physics::vehicle::{
    BUILTIN_TANK_VEHICLE_TOML, BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML, MAX_VEHICLE_DEF_BYTES,
    VehicleDefinition,
};
use etgold_physics::{TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleType};
use glam::Vec3;

use crate::glb::{GeoAccum, GlbBuilder};
use crate::manifest::{
    MAX_WORLD_VEHICLES, WorldVehicleSpec, clean_pack_path, is_allowed_stock_path,
};
use crate::{ModkitError, SOURCE_DIR, collect_files, io_err};

/// File suffix for data-driven vehicle definitions (`vehicles/<name>.vehicle.toml`).
pub const VEHICLE_DEF_SUFFIX: &str = ".vehicle.toml";

/// Directory name holding vehicle definitions at the pack root or under `src/`.
pub const VEHICLE_DEFS_DIR: &str = "vehicles";

/// Standard stock W:ET model prefixes allowed when `allow_stock_models = true`.
const STOCK_VEHICLE_MODEL_PREFIXES: &[&str] = &[
    "models/mapobjects/",
    "models/multiplayer/",
    "models/props/",
    "models/weapons2/",
];

/// Validated custom vehicle definition ready to package at `vehicles/<name>.vehicle.toml`.
#[derive(Debug, Clone)]
pub struct PackagedVehicleDef {
    /// Canonical `.pk3` VFS path (`vehicles/<name>.vehicle.toml`).
    pub vfs_path: String,
    /// Parsed and bounds-validated vehicle definition.
    pub definition: VehicleDefinition,
    /// Original UTF-8 TOML bytes to embed in the `.pk3`.
    pub raw_bytes: Vec<u8>,
    /// Source file path on disk (normalized relative to `pack_dir`).
    pub source_path: PathBuf,
}

/// Canonical built-in vehicle definition TOML entries (`tank` and `transport_truck`).
#[must_use]
pub fn builtin_vehicle_def_files() -> [(&'static str, &'static [u8]); 2] {
    [
        (
            "vehicles/tank.vehicle.toml",
            BUILTIN_TANK_VEHICLE_TOML.as_bytes(),
        ),
        (
            "vehicles/transport_truck.vehicle.toml",
            BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML.as_bytes(),
        ),
    ]
}

/// Returns `true` when `path` is a `<name>.vehicle.toml` filename.
#[must_use]
pub fn is_vehicle_def_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            name.len() > VEHICLE_DEF_SUFFIX.len()
                && name.to_ascii_lowercase().ends_with(VEHICLE_DEF_SUFFIX)
        })
}

fn normalize_disk_key(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
        .to_ascii_lowercase()
}

/// Discover all custom `.vehicle.toml` source files from `[[world.vehicles]]`,
/// `<pack_dir>/vehicles/`, and `<pack_dir>/src/vehicles/`, deduplicated and sorted.
///
/// # Errors
/// Returns [`ModkitError`] if a directory cannot be read.
pub fn discover_vehicle_def_sources(
    pack_dir: &Path,
    explicit: &[WorldVehicleSpec],
) -> Result<Vec<PathBuf>, ModkitError> {
    let mut by_key: BTreeMap<String, PathBuf> = BTreeMap::new();

    for entry in explicit {
        let full = clean_pack_path(pack_dir, &entry.definition);
        by_key.entry(normalize_disk_key(&full)).or_insert(full);
    }

    for dir in [
        pack_dir.join(VEHICLE_DEFS_DIR),
        pack_dir.join(SOURCE_DIR).join(VEHICLE_DEFS_DIR),
    ] {
        if !dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        collect_files(&dir, &mut files)?;
        files.sort();
        for path in files {
            if is_vehicle_def_file(&path) {
                let norm = clean_pack_path(pack_dir, path.strip_prefix(pack_dir).unwrap_or(&path));
                by_key.entry(normalize_disk_key(&norm)).or_insert(norm);
            }
        }
    }

    let mut out: Vec<PathBuf> = by_key.into_values().collect();
    out.sort();
    Ok(out)
}

/// Load, parse, and validate every custom `.vehicle.toml` definition in `pack_dir`.
///
/// Enforces file size, schema/bounds validation, seat count caps, filename-stem parity, duplicate
/// name rejection, collision-box envelope checks, and suspension-probe bounds.
///
/// # Errors
/// Returns [`ModkitError`] on I/O failure or any validation error.
pub fn load_and_validate_vehicle_defs(
    pack_dir: &Path,
    explicit: &[WorldVehicleSpec],
) -> Result<Vec<PackagedVehicleDef>, ModkitError> {
    let sources = discover_vehicle_def_sources(pack_dir, explicit)?;
    if sources.len() > MAX_WORLD_VEHICLES {
        return Err(ModkitError::Content(format!(
            "pack defines {} custom vehicles, exceeding limit ({MAX_WORLD_VEHICLES})",
            sources.len()
        )));
    }

    let mut seen_names = BTreeSet::new();
    let mut out = Vec::with_capacity(sources.len());

    for source_path in sources {
        let meta = fs::metadata(&source_path).map_err(io_err(&source_path))?;
        if !meta.is_file() {
            return Err(ModkitError::Content(format!(
                "vehicle definition '{}' is not a regular file",
                source_path.display()
            )));
        }
        if meta.len() > MAX_VEHICLE_DEF_BYTES as u64 {
            return Err(ModkitError::Content(format!(
                "vehicle definition '{}' is {} bytes, over the {MAX_VEHICLE_DEF_BYTES}-byte limit",
                source_path.display(),
                meta.len()
            )));
        }
        let raw_bytes = fs::read(&source_path).map_err(io_err(&source_path))?;
        let text = String::from_utf8(raw_bytes.clone()).map_err(|e| {
            ModkitError::Content(format!(
                "vehicle definition '{}' is not valid UTF-8: {e}",
                source_path.display()
            ))
        })?;
        let definition = VehicleDefinition::parse_toml(&text).map_err(|e| {
            ModkitError::Content(format!(
                "vehicle definition '{}': {e}",
                source_path.display()
            ))
        })?;

        let file_name = source_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let stem = file_name
            .get(..file_name.len().saturating_sub(VEHICLE_DEF_SUFFIX.len()))
            .unwrap_or("");
        if !stem.eq_ignore_ascii_case(&definition.name) {
            return Err(ModkitError::Content(format!(
                "vehicle definition '{}' declares name '{}', which must match filename stem \
                 '{stem}'",
                source_path.display(),
                definition.name
            )));
        }

        if !seen_names.insert(definition.name.clone()) {
            return Err(ModkitError::Content(format!(
                "duplicate vehicle definition name '{}' (at '{}')",
                definition.name,
                source_path.display()
            )));
        }

        validate_vehicle_collision_and_probes(&definition, &source_path)?;

        let vfs_path = format!("{VEHICLE_DEFS_DIR}/{}{VEHICLE_DEF_SUFFIX}", definition.name);
        out.push(PackagedVehicleDef {
            vfs_path,
            definition,
            raw_bytes,
            source_path,
        });
    }

    out.sort_by(|a, b| a.vfs_path.cmp(&b.vfs_path));
    Ok(out)
}

/// Authoring-time geometric checks: collision sub-boxes stay inside the hull envelope and
/// suspension probes sit within a sensible margin of the hull footprint.
fn validate_vehicle_collision_and_probes(
    def: &VehicleDefinition,
    source_path: &Path,
) -> Result<(), ModkitError> {
    const BOX_MARGIN: f32 = 32.0;
    const PROBE_MARGIN: f32 = 64.0;

    for (idx, bx) in def.hull.collision_boxes.iter().enumerate() {
        for axis in 0..3 {
            if bx.mins[axis] < def.hull.mins[axis] - BOX_MARGIN
                || bx.maxs[axis] > def.hull.maxs[axis] + BOX_MARGIN
            {
                return Err(ModkitError::Content(format!(
                    "vehicle '{}' ({}): hull.collision_boxes[{idx}] axis {axis} \
                     [{}, {}] exceeds hull envelope [{}, {}] ± {BOX_MARGIN}",
                    def.name,
                    source_path.display(),
                    bx.mins[axis],
                    bx.maxs[axis],
                    def.hull.mins[axis],
                    def.hull.maxs[axis]
                )));
            }
        }
    }

    for (idx, &[px, py]) in def.suspension.probes.iter().enumerate() {
        if px < def.hull.mins[0] - PROBE_MARGIN
            || px > def.hull.maxs[0] + PROBE_MARGIN
            || py < def.hull.mins[1] - PROBE_MARGIN
            || py > def.hull.maxs[1] + PROBE_MARGIN
        {
            return Err(ModkitError::Content(format!(
                "vehicle '{}' ({}): suspension.probes[{idx}] [{px}, {py}] lies far outside hull \
                 XY bounds [{}, {}]..[{}, {}]",
                def.name,
                source_path.display(),
                def.hull.mins[0],
                def.hull.mins[1],
                def.hull.maxs[0],
                def.hull.maxs[1]
            )));
        }
    }

    Ok(())
}

fn is_allowed_vehicle_stock_model(
    vfs_path: &str,
    allow_stock_models: bool,
    allow_stock_paths: &[String],
) -> bool {
    if is_allowed_stock_path(vfs_path, allow_stock_paths) {
        return true;
    }
    if !allow_stock_models {
        return false;
    }
    let lower = vfs_path.to_ascii_lowercase();
    lower.ends_with(".md3")
        && STOCK_VEHICLE_MODEL_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

/// Validate that all model, audio, and `.etgfx` asset paths referenced by `def` are either
/// packaged in the world pack or permitted as stock W:ET VFS assets.
///
/// # Errors
/// Returns [`ModkitError::Content`] describing the first missing asset reference.
pub fn validate_vehicle_def_assets(
    pack_dir: &Path,
    def: &VehicleDefinition,
    allow_stock_models: bool,
    allow_stock_paths: &[String],
    has_packaged_file: impl Fn(&str) -> bool,
) -> Result<(), ModkitError> {
    let check_model = |field: &str, path: &str| -> Result<(), ModkitError> {
        if has_packaged_file(path)
            || is_allowed_vehicle_stock_model(path, allow_stock_models, allow_stock_paths)
        {
            return Ok(());
        }
        let expected = pack_dir.join(SOURCE_DIR).join(path);
        Err(ModkitError::Content(format!(
            "vehicle '{}' {field} references missing model '{path}' (expected at '{}'); \
             add it under src/ or permit stock paths in [world]",
            def.name,
            expected.display()
        )))
    };

    check_model("render.model_lod0", &def.render.model_lod0)?;
    for (field, opt) in [
        ("render.model_lod1", &def.render.model_lod1),
        ("render.damaged_model", &def.render.damaged_model),
        ("render.stock_hull_allies", &def.render.stock_hull_allies),
        ("render.stock_hull_axis", &def.render.stock_hull_axis),
        (
            "render.stock_turret_allies",
            &def.render.stock_turret_allies,
        ),
        ("render.stock_turret_axis", &def.render.stock_turret_axis),
        ("render.stock_damaged_axis", &def.render.stock_damaged_axis),
    ] {
        if let Some(path) = opt {
            check_model(field, path)?;
        }
    }

    let check_sound = |field: &str, path: &str| -> Result<(), ModkitError> {
        let stock_audio = allow_stock_models && path.to_ascii_lowercase().starts_with("sound/");
        if !has_packaged_file(path)
            && !stock_audio
            && !is_allowed_stock_path(path, allow_stock_paths)
        {
            let expected = pack_dir.join(SOURCE_DIR).join(path);
            return Err(ModkitError::Content(format!(
                "vehicle '{}' {field} references missing sound '{path}' (expected at '{}')",
                def.name,
                expected.display()
            )));
        }
        Ok(())
    };

    for (field, opt) in [
        ("audio.idle_loop", &def.audio.idle_loop),
        ("audio.move_loop", &def.audio.move_loop),
        ("audio.rev_up", &def.audio.rev_up),
        ("audio.rev_down", &def.audio.rev_down),
        ("audio.track_or_tyre_loop", &def.audio.track_or_tyre_loop),
        ("audio.turret_start", &def.audio.turret_start),
        ("audio.turret_spin", &def.audio.turret_spin),
        ("audio.turret_stop", &def.audio.turret_stop),
        ("audio.horn", &def.audio.horn),
        ("audio.weapon_fire", &def.audio.weapon_fire),
        ("audio.main_weapon_fire", &def.audio.main_weapon_fire),
        ("audio.mg_fire", &def.audio.mg_fire),
        ("audio.mg_overheat", &def.audio.mg_overheat),
        ("audio.destruction", &def.audio.destruction),
        ("audio.suspension_thump", &def.audio.suspension_thump),
    ] {
        if let Some(path) = opt {
            check_sound(field, path)?;
        }
    }
    if let Some(path) = def
        .weapons
        .main_cannon
        .as_ref()
        .and_then(|c| c.fire_sound.as_deref())
    {
        check_sound("weapons.main_cannon.fire_sound", path)?;
    }
    if let Some(path) = def
        .weapons
        .top_mg
        .as_ref()
        .and_then(|m| m.fire_sound.as_deref())
    {
        check_sound("weapons.top_mg.fire_sound", path)?;
    }
    for (idx, custom) in def.weapons.custom.iter().enumerate() {
        if let Some(path) = custom.fire_sound.as_deref() {
            check_sound(&format!("weapons.custom[{idx}].fire_sound"), path)?;
        }
    }

    for (field, opt) in [
        ("effects.exhaust", &def.effects.exhaust),
        ("effects.damaged_smoke", &def.effects.damaged_smoke),
        ("effects.critical_fire", &def.effects.critical_fire),
        ("effects.destruction", &def.effects.destruction),
        ("effects.main_muzzle", &def.effects.main_muzzle),
        ("effects.mg_muzzle", &def.effects.mg_muzzle),
    ] {
        if let Some(path) = opt
            && !has_packaged_file(path)
            && !is_allowed_stock_path(path, allow_stock_paths)
        {
            let expected = pack_dir.join(SOURCE_DIR).join(path);
            return Err(ModkitError::Content(format!(
                "vehicle '{}' {field} references missing effect '{path}' (expected at '{}')",
                def.name,
                expected.display()
            )));
        }
    }

    Ok(())
}

/// Validate a packaged `.glb` vehicle model parses cleanly within [`GlbLimits::runtime_prop`].
///
/// Logs an authoring warning if declared seat `attach_tag` nodes are absent from the GLB.
///
/// # Errors
/// Returns [`ModkitError::Content`] if the `.glb` is corrupt or empty.
pub fn validate_packaged_vehicle_glb(
    vfs_path: &str,
    bytes: &[u8],
    def: &VehicleDefinition,
) -> Result<(), ModkitError> {
    let scene = GlbScene::from_bytes(bytes, &GlbLimits::runtime_prop()).map_err(|e| {
        ModkitError::Content(format!(
            "vehicle '{}' model '{vfs_path}' is not a valid runtime GLB: {e}",
            def.name
        ))
    })?;
    if scene.primitives.is_empty() {
        return Err(ModkitError::Content(format!(
            "vehicle '{}' model '{vfs_path}' contains no renderable mesh primitives",
            def.name
        )));
    }
    for seat in &def.seats {
        if !scene.tags.iter().any(|t| t.name == seat.attach_tag) {
            tracing::warn!(
                vehicle = def.name,
                model = vfs_path,
                tag = seat.attach_tag,
                "vehicle GLB is missing seat attachment tag (falling back to seat.local_offset)"
            );
        }
    }
    Ok(())
}

/// Generated vehicle `.glb` asset bundle `(vfs_path, glb_bytes)` for both LOD levels.
#[derive(Debug, Clone)]
pub struct VehicleGlbBundle {
    /// Archetype these models represent.
    pub vehicle_type: VehicleType,
    /// High-detail LOD0 binary glTF (`models/vehicles/<name>_lod0.glb`).
    pub lod0_path: String,
    /// Encoded LOD0 `.glb` bytes.
    pub lod0_bytes: Vec<u8>,
    /// Reduced-poly LOD1 binary glTF (`models/vehicles/<name>_lod1.glb`) for far/Low-tier draw.
    pub lod1_path: String,
    /// Encoded LOD1 `.glb` bytes.
    pub lod1_bytes: Vec<u8>,
}

/// Generate original LOD0 and LOD1 `.glb` assets for every Native vehicle archetype
/// (Battle Tank and Transport Truck).
pub fn build_all_vehicle_glbs() -> Result<Vec<VehicleGlbBundle>, String> {
    Ok(vec![build_tank_glbs()?, build_transport_truck_glbs()?])
}

/// Generate original LOD0 and LOD1 `.glb` models for [`VehicleType::Tank`].
pub fn build_tank_glbs() -> Result<VehicleGlbBundle, String> {
    Ok(VehicleGlbBundle {
        vehicle_type: VehicleType::Tank,
        lod0_path: TANK_SPEC.model_path.to_owned(),
        lod0_bytes: build_tank_glb(false)?,
        lod1_path: TANK_SPEC.lod1_model_path.to_owned(),
        lod1_bytes: build_tank_glb(true)?,
    })
}

/// Generate original LOD0 and LOD1 `.glb` models for [`VehicleType::TransportTruck`].
pub fn build_transport_truck_glbs() -> Result<VehicleGlbBundle, String> {
    Ok(VehicleGlbBundle {
        vehicle_type: VehicleType::TransportTruck,
        lod0_path: TRANSPORT_TRUCK_SPEC.model_path.to_owned(),
        lod0_bytes: build_truck_glb(false)?,
        lod1_path: TRANSPORT_TRUCK_SPEC.lod1_model_path.to_owned(),
        lod1_bytes: build_truck_glb(true)?,
    })
}

/// Build an original Tank `.glb` (`lod1 == true` emits a simplified low-poly mesh).
pub fn build_tank_glb(lod1: bool) -> Result<Vec<u8>, String> {
    let mut b = GlbBuilder::new();

    // Materials: olive armor steel, dark rubber/iron tracks, gunmetal barrel.
    let mat_armor = b.add_material("tank_armor", [0.30, 0.34, 0.25, 1.0], 0.35, 0.72);
    let mat_track = b.add_material("tank_tracks", [0.14, 0.14, 0.15, 1.0], 0.25, 0.88);
    let mat_gun = b.add_material("tank_gunmetal", [0.20, 0.22, 0.23, 1.0], 0.65, 0.45);

    // Hull mesh (lower tub + upper sloped glacis + engine deck).
    let mut hull_geo = GeoAccum::default();
    hull_geo.push_box(Vec3::new(-94.0, -38.0, 12.0), Vec3::new(92.0, 38.0, 56.0));
    if !lod1 {
        // Armored side fenders & rear engine louver deck.
        hull_geo.push_box(Vec3::new(-92.0, 38.0, 38.0), Vec3::new(90.0, 56.0, 48.0));
        hull_geo.push_box(Vec3::new(-92.0, -56.0, 38.0), Vec3::new(90.0, -38.0, 48.0));
        hull_geo.push_box(Vec3::new(-86.0, -32.0, 56.0), Vec3::new(-32.0, 32.0, 64.0));
        // Sloped front glacis plate box.
        hull_geo.push_box(Vec3::new(62.0, -34.0, 34.0), Vec3::new(96.0, 34.0, 50.0));
    }
    let hull_mesh = b.add_mesh("tank_hull_mesh", &hull_geo, mat_armor)?;

    // Left & right track assemblies.
    let mut left_tread = GeoAccum::default();
    left_tread.push_box(Vec3::new(-92.0, 38.0, 0.0), Vec3::new(92.0, 56.0, 38.0));
    let left_tread_mesh = b.add_mesh("tank_tread_left_mesh", &left_tread, mat_track)?;

    let mut right_tread = GeoAccum::default();
    right_tread.push_box(Vec3::new(-92.0, -56.0, 0.0), Vec3::new(92.0, -38.0, 38.0));
    let right_tread_mesh = b.add_mesh("tank_tread_right_mesh", &right_tread, mat_track)?;

    // Main turret mesh (authored relative to `TANK_SPEC.turret_pivot_local`).
    let mut turret_geo = GeoAccum::default();
    turret_geo.push_box(Vec3::new(-44.0, -34.0, 0.0), Vec3::new(38.0, 34.0, 30.0));
    if !lod1 {
        // Commander cupola + bustle rack.
        turret_geo.push_box(Vec3::new(-28.0, -14.0, 30.0), Vec3::new(-2.0, 14.0, 40.0));
        turret_geo.push_box(Vec3::new(-58.0, -28.0, 8.0), Vec3::new(-44.0, 28.0, 26.0));
    }
    let turret_mesh = b.add_mesh("tank_turret_mesh", &turret_geo, mat_armor)?;

    // Main cannon barrel (relative to turret pivot).
    let mut barrel_geo = GeoAccum::default();
    barrel_geo.push_box(Vec3::new(28.0, -10.0, 2.0), Vec3::new(46.0, 10.0, 18.0));
    barrel_geo.push_box(Vec3::new(46.0, -4.5, 5.5), Vec3::new(124.0, 4.5, 14.5));
    if !lod1 {
        // Muzzle brake.
        barrel_geo.push_box(Vec3::new(118.0, -7.0, 3.5), Vec3::new(128.0, 7.0, 16.5));
    }
    let barrel_mesh = b.add_mesh("tank_barrel_mesh", &barrel_geo, mat_gun)?;

    // Top-mounted MG cradle & barrel (relative to `top_mg_pivot_offset`).
    let mut mg_geo = GeoAccum::default();
    mg_geo.push_box(Vec3::new(-12.0, -4.0, -4.0), Vec3::new(14.0, 4.0, 6.0));
    mg_geo.push_box(Vec3::new(14.0, -2.0, -1.0), Vec3::new(38.0, 2.0, 3.0));
    let mg_mesh = b.add_mesh("tank_top_mg_mesh", &mg_geo, mat_gun)?;

    // Build named node hierarchy + `tag_*` attachment nodes.
    let tag_muzzle_cannon = b.add_node(
        "tag_muzzle_cannon",
        None,
        TANK_SPEC.cannon_muzzle_offset,
        Vec::new(),
    );
    let barrel_node = b.add_node(
        "barrel",
        Some(barrel_mesh),
        Vec3::ZERO,
        vec![tag_muzzle_cannon],
    );

    let tag_muzzle_top_mg = b.add_node(
        "tag_muzzle_top_mg",
        None,
        Vec3::new(38.0, 0.0, 1.0),
        Vec::new(),
    );
    let top_mg_node = b.add_node(
        "top_mg_mount",
        Some(mg_mesh),
        TANK_SPEC.top_mg_pivot_offset,
        vec![tag_muzzle_top_mg],
    );

    let seat1_rel = TANK_SPEC.seats[1].local_offset - TANK_SPEC.turret_pivot_local;
    let tag_seat_top_mg = b.add_node(TANK_SPEC.seats[1].tag_name, None, seat1_rel, Vec::new());

    let turret_node = b.add_node(
        "turret",
        Some(turret_mesh),
        TANK_SPEC.turret_pivot_local,
        vec![barrel_node, top_mg_node, tag_seat_top_mg],
    );

    let tread_l_node = b.add_node("tread_left", Some(left_tread_mesh), Vec3::ZERO, Vec::new());
    let tread_r_node = b.add_node(
        "tread_right",
        Some(right_tread_mesh),
        Vec3::ZERO,
        Vec::new(),
    );
    let tag_seat_driver = b.add_node(
        TANK_SPEC.seats[0].tag_name,
        None,
        TANK_SPEC.seats[0].local_offset,
        Vec::new(),
    );

    let hull_node = b.add_node(
        "hull",
        Some(hull_mesh),
        Vec3::ZERO,
        vec![tread_l_node, tread_r_node, turret_node, tag_seat_driver],
    );

    b.finish(vec![hull_node])
}

/// Build an original Transport Truck `.glb` (`lod1 == true` emits a simplified low-poly mesh).
pub fn build_truck_glb(lod1: bool) -> Result<Vec<u8>, String> {
    let mut b = GlbBuilder::new();

    let mat_body = b.add_material("truck_body", [0.34, 0.36, 0.28, 1.0], 0.20, 0.78);
    let mat_wood = b.add_material("truck_bed_wood", [0.42, 0.32, 0.21, 1.0], 0.05, 0.90);
    let mat_tire = b.add_material("truck_tire", [0.12, 0.12, 0.13, 1.0], 0.08, 0.92);

    // Chassis + cab + engine hood.
    let mut hull_geo = GeoAccum::default();
    // Main chassis frame rails.
    hull_geo.push_box(Vec3::new(-106.0, -34.0, 14.0), Vec3::new(104.0, 34.0, 28.0));
    // Engine hood + front grille.
    hull_geo.push_box(Vec3::new(66.0, -30.0, 28.0), Vec3::new(106.0, 30.0, 56.0));
    // Cab lower body + roof.
    hull_geo.push_box(Vec3::new(26.0, -36.0, 28.0), Vec3::new(66.0, 36.0, 52.0));
    hull_geo.push_box(Vec3::new(24.0, -36.0, 74.0), Vec3::new(64.0, 36.0, 80.0));
    if !lod1 {
        // Cab A/B pillars + front bumper.
        hull_geo.push_box(Vec3::new(60.0, 30.0, 52.0), Vec3::new(66.0, 36.0, 74.0));
        hull_geo.push_box(Vec3::new(60.0, -36.0, 52.0), Vec3::new(66.0, -30.0, 74.0));
        hull_geo.push_box(Vec3::new(24.0, 30.0, 52.0), Vec3::new(30.0, 36.0, 74.0));
        hull_geo.push_box(Vec3::new(24.0, -36.0, 52.0), Vec3::new(30.0, -30.0, 74.0));
        hull_geo.push_box(Vec3::new(102.0, -38.0, 18.0), Vec3::new(110.0, 38.0, 28.0));
    }
    let hull_mesh = b.add_mesh("truck_hull_mesh", &hull_geo, mat_body)?;

    // Open rear troop-transport cargo bed (floor, side walls, tailgate, passenger benches).
    let mut bed_geo = GeoAccum::default();
    bed_geo.push_box(Vec3::new(-106.0, -42.0, 28.0), Vec3::new(18.0, 42.0, 34.0));
    // Left & right side walls.
    bed_geo.push_box(Vec3::new(-106.0, 36.0, 34.0), Vec3::new(18.0, 42.0, 62.0));
    bed_geo.push_box(Vec3::new(-106.0, -42.0, 34.0), Vec3::new(18.0, -36.0, 62.0));
    // Low rear tailgate (open top so rear-bed passengers are clearly visible).
    bed_geo.push_box(
        Vec3::new(-108.0, -40.0, 34.0),
        Vec3::new(-102.0, 40.0, 52.0),
    );
    if !lod1 {
        // Left & right wooden troop benches for the 6 rear passengers.
        bed_geo.push_box(Vec3::new(-98.0, 16.0, 34.0), Vec3::new(10.0, 34.0, 44.0));
        bed_geo.push_box(Vec3::new(-98.0, -34.0, 34.0), Vec3::new(10.0, -16.0, 44.0));
    }
    let bed_mesh = b.add_mesh("truck_bed_mesh", &bed_geo, mat_wood)?;

    // Wheel mesh (shared across 4 named wheel nodes: wheel_fl, wheel_fr, wheel_rl, wheel_rr).
    let mut wheel_geo = GeoAccum::default();
    let r = TRANSPORT_TRUCK_SPEC.wheel_radius;
    if lod1 {
        wheel_geo.push_box(Vec3::new(-r, -7.0, -r), Vec3::new(r, 7.0, r));
    } else {
        // Octagonal tire prism approximated with two rotated boxes / chamfered tread blocks.
        wheel_geo.push_box(Vec3::new(-r, -7.5, -r * 0.72), Vec3::new(r, 7.5, r * 0.72));
        wheel_geo.push_box(Vec3::new(-r * 0.72, -7.5, -r), Vec3::new(r * 0.72, 7.5, r));
    }
    let wheel_mesh = b.add_mesh("truck_wheel_mesh", &wheel_geo, mat_tire)?;

    let wheel_fl = b.add_node(
        "wheel_fl",
        Some(wheel_mesh),
        Vec3::new(72.0, 38.0, r),
        Vec::new(),
    );
    let wheel_fr = b.add_node(
        "wheel_fr",
        Some(wheel_mesh),
        Vec3::new(72.0, -38.0, r),
        Vec::new(),
    );
    let wheel_rl = b.add_node(
        "wheel_rl",
        Some(wheel_mesh),
        Vec3::new(-64.0, 38.0, r),
        Vec::new(),
    );
    let wheel_rr = b.add_node(
        "wheel_rr",
        Some(wheel_mesh),
        Vec3::new(-64.0, -38.0, r),
        Vec::new(),
    );
    let bed_node = b.add_node("cargo_bed", Some(bed_mesh), Vec3::ZERO, Vec::new());

    let mut hull_children = vec![bed_node, wheel_fl, wheel_fr, wheel_rl, wheel_rr];
    for seat in TRANSPORT_TRUCK_SPEC.seats {
        let tag_node = b.add_node(seat.tag_name, None, seat.local_offset, Vec::new());
        hull_children.push(tag_node);
    }

    let hull_node = b.add_node("hull", Some(hull_mesh), Vec3::ZERO, hull_children);
    b.finish(vec![hull_node])
}

/// Iron Valley's pack-shipped light car definition (`maps/ironvalley/vehicles/`).
pub const LIGHT_CAR_VEHICLE_TOML: &str =
    include_str!("../../../maps/ironvalley/vehicles/light_car.vehicle.toml");

/// Parse and validate a light car definition (`light_car.vehicle.toml`) for packaging.
fn light_car_definition(toml_text: &str) -> Result<VehicleDefinition, String> {
    VehicleDefinition::parse_toml(toml_text).map_err(|e| format!("light_car.vehicle.toml: {e}"))
}

/// Map-relative directory of the Blender-authored light car (`build.py`, `light_car.glb`,
/// `light_car_lod1.glb`, concept art and original textures).
pub const LIGHT_CAR_MODEL_DIR: &str = "vehicles/light_car";

/// Locate the authored light car model directory: `<pack_dir>/vehicles/light_car`, then the
/// repository copy (`maps/ironvalley/vehicles/light_car`, cwd-relative or crate-relative).
fn resolve_light_car_model_dir(pack_dir: Option<&Path>) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Some(dir) = pack_dir {
        candidates.push(dir.join(LIGHT_CAR_MODEL_DIR));
    }
    candidates.push(Path::new("maps/ironvalley").join(LIGHT_CAR_MODEL_DIR));
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../maps/ironvalley")
            .join(LIGHT_CAR_MODEL_DIR),
    );
    candidates
        .iter()
        .find(|dir| dir.join("light_car.glb").is_file())
        .cloned()
        .ok_or_else(|| {
            let searched = candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!("could not locate the authored light car models (searched: {searched})")
        })
}

/// Load the Blender-authored LOD0 and LOD1 `.glb` models for the `light_car` definition `def`
/// (`maps/ironvalley/vehicles/light_car/build.py`), packaged at the paths `def.render` declares.
pub fn load_light_car_glbs(
    def: &VehicleDefinition,
    pack_dir: Option<&Path>,
) -> Result<VehicleGlbBundle, String> {
    let dir = resolve_light_car_model_dir(pack_dir)?;
    let read = |name: &str| {
        let path = dir.join(name);
        fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))
    };
    let lod1_path = def
        .render
        .model_lod1
        .clone()
        .unwrap_or_else(|| "models/vehicles/light_car_lod1.glb".to_owned());
    Ok(VehicleGlbBundle {
        vehicle_type: VehicleType::TransportTruck,
        lod0_path: def.render.model_lod0.clone(),
        lod0_bytes: read("light_car.glb")?,
        lod1_path,
        lod1_bytes: read("light_car_lod1.glb")?,
    })
}

/// Iron Valley's pack-shipped custom vehicles: `(vfs_path, bytes)` for every
/// `vehicles/*.vehicle.toml` definition plus its authored LOD0/LOD1 `.glb` models.
///
/// Prefers `<pack_dir>/vehicles/light_car.vehicle.toml` over the embedded copy so the map
/// directory stays the source of truth.
pub fn iron_valley_vehicle_files(
    pack_dir: Option<&Path>,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let override_path = pack_dir
        .map(|dir| dir.join(VEHICLE_DEFS_DIR).join("light_car.vehicle.toml"))
        .filter(|p| p.is_file());
    let text = match &override_path {
        Some(path) => {
            fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?
        }
        None => LIGHT_CAR_VEHICLE_TOML.to_owned(),
    };
    if text.len() > MAX_VEHICLE_DEF_BYTES {
        return Err(format!(
            "light_car.vehicle.toml is {} bytes, over the {MAX_VEHICLE_DEF_BYTES}-byte limit",
            text.len()
        ));
    }
    let def = light_car_definition(&text)?;
    if def.name != "light_car" {
        return Err(format!(
            "light_car.vehicle.toml declares name '{}', expected 'light_car'",
            def.name
        ));
    }
    validate_vehicle_collision_and_probes(&def, Path::new("light_car.vehicle.toml"))
        .map_err(|e| e.to_string())?;
    let bundle = load_light_car_glbs(&def, pack_dir)?;
    for (path, bytes) in [
        (&bundle.lod0_path, &bundle.lod0_bytes),
        (&bundle.lod1_path, &bundle.lod1_bytes),
    ] {
        validate_packaged_vehicle_glb(path, bytes, &def).map_err(|e| e.to_string())?;
    }
    Ok(vec![
        (
            format!("{VEHICLE_DEFS_DIR}/light_car{VEHICLE_DEF_SUFFIX}"),
            text.into_bytes(),
        ),
        (bundle.lod0_path, bundle.lod0_bytes),
        (bundle.lod1_path, bundle.lod1_bytes),
    ])
}

#[cfg(test)]
mod tests {
    use etgold_models::GlbAlphaMode;
    use etgold_physics::vehicle::definition::STOCK_TEAM_VEHICLE_DEFS;
    use etgold_physics::{
        DynamicVehicleSpec, VehicleMoveState, to_vehicle_spec,
        vehicle_seat_world_transform_with_spec,
    };

    use super::*;

    // Two-sided Möller–Trumbore so a camera inside a closed cab also hits the exit face.
    fn blocks_view(eye: Vec3, dir: Vec3, [a, b, c]: [Vec3; 3]) -> bool {
        let ab = b - a;
        let ac = c - a;
        let p = dir.cross(ac);
        let det = ab.dot(p);
        if det.abs() < 1e-6 {
            return false;
        }
        let offset = eye - a;
        let q = offset.cross(ab);
        let u = offset.dot(p) / det;
        let v = dir.dot(q) / det;
        u >= 0.0 && v >= 0.0 && u + v <= 1.0 && ac.dot(q) / det >= 0.0
    }

    fn driver_eye(spec: &DynamicVehicleSpec) -> Vec3 {
        let kind = spec
            .legacy_vehicle_type
            .unwrap_or(VehicleType::TransportTruck);
        let state = VehicleMoveState::spawn(kind, Vec3::ZERO, 0.0, 0);
        vehicle_seat_world_transform_with_spec(&state, spec, 0)
            .expect("driver seat")
            .eye_origin
    }

    fn assert_driver_view(spec: &DynamicVehicleSpec, path: &str, bytes: &[u8]) {
        let eye = driver_eye(spec);
        let mut scene = GlbScene::from_bytes(bytes, &GlbLimits::runtime_prop()).expect("vehicle");
        scene.convert_to_id_tech_axes();

        // Check the horizon and a little of the road or water below it. Ignore window glass.
        let down = 4.0_f32.to_radians().tan();
        let mut directions = vec![Vec3::X, Vec3::X - down * Vec3::Z];
        if spec.name == "amtrac_lvt" {
            // The closed cab can clear the horizon while blocking the lower windscreen.
            let pitch = 30.0_f32.to_radians().tan();
            for yaw in [-30.0_f32, 0.0, 30.0] {
                let (sin, cos) = yaw.to_radians().sin_cos();
                directions.push(Vec3::new(cos, sin, -pitch));
            }
        }
        for prim in &scene.primitives {
            if prim
                .material
                .is_some_and(|i| scene.materials[i].alpha_mode == GlbAlphaMode::Blend)
            {
                continue;
            }
            for indices in prim.indices.as_chunks::<3>().0 {
                let triangle = indices.map(|i| prim.positions[i as usize]);
                for &dir in &directions {
                    assert!(
                        !blocks_view(eye, dir, triangle),
                        "{} {path} {:?} blocks driver at {eye:?} looking {dir:?}",
                        spec.name,
                        prim.node_name
                    );
                }
            }
        }

        // A passenger directly ahead (dinghy scout, launch aft seat) also needs helmet room.
        for seat in &spec.seats[1..] {
            let delta = seat.local_offset + seat.eye_offset - eye;
            if seat.exposed && delta.x > 0.0 && delta.y.abs() < 8.0 {
                assert!(
                    -delta.z - down * delta.x >= 6.0,
                    "{path} driver cannot see over {}",
                    seat.label
                );
            }
        }
    }

    #[test]
    fn dinghy_has_an_opaque_floor_above_the_water_between_benches() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../maps/dublonisland");
        let definition = VehicleDefinition::parse_toml(include_str!(
            "../../../maps/dublonisland/vehicles/motor_dinghy.vehicle.toml"
        ))
        .expect("dinghy");
        let spec = to_vehicle_spec(&definition);
        let draft = spec.buoyancy.as_ref().expect("draft").draft;
        for path in [&spec.model_path, &spec.lod1_model_path] {
            let bytes = fs::read(pack.join(SOURCE_DIR).join(path)).expect("dinghy GLB");
            let mut scene = GlbScene::from_bytes(&bytes, &GlbLimits::runtime_prop()).unwrap();
            scene.convert_to_id_tech_axes();
            // Sample both the runners and the seams between them, clear of ribs and seats.
            for x in [-19.0, 6.0, 36.0] {
                for y in [-9.0, -6.0, -3.0, 0.0, 3.0, 6.0, 9.0] {
                    let water = Vec3::new(x, y, draft + 1.0);
                    let dry = scene.primitives.iter().any(|prim| {
                        if prim
                            .material
                            .is_some_and(|i| scene.materials[i].alpha_mode == GlbAlphaMode::Blend)
                        {
                            return false;
                        }
                        prim.indices.as_chunks::<3>().0.iter().any(|indices| {
                            let tri = indices.map(|i| prim.positions[i as usize]);
                            blocks_view(water, Vec3::Z, tri)
                        })
                    });
                    assert!(dry, "{path} exposes water at {water:?}");
                }
            }
        }
    }

    #[test]
    fn map_vehicle_drivers_can_see_forward_at_both_detail_levels() {
        let maps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../maps");
        for map in ["dublonisland", "reference_outpost"] {
            let pack = maps.join(map);
            let defs = load_and_validate_vehicle_defs(&pack, &[]).expect("vehicle definitions");
            assert!(!defs.is_empty(), "missing vehicles for {map}");
            for def in defs {
                let spec = to_vehicle_spec(&def.definition);
                for path in [&spec.model_path, &spec.lod1_model_path] {
                    let bytes = fs::read(pack.join(SOURCE_DIR).join(path)).expect("vehicle GLB");
                    assert_driver_view(&spec, path, &bytes);
                }
            }
        }
        let car = light_car_definition(LIGHT_CAR_VEHICLE_TOML).expect("light car");
        let models = load_light_car_glbs(&car, None).expect("Iron Valley light car");
        let spec = to_vehicle_spec(&car);
        assert_driver_view(&spec, &models.lod0_path, &models.lod0_bytes);
        assert_driver_view(&spec, &models.lod1_path, &models.lod1_bytes);
    }

    #[test]
    fn builtin_vehicle_drivers_can_see_forward_through_bundled_geometry() {
        let models = build_all_vehicle_glbs().expect("built-in models");
        let cab = "etgold-client/assets/vehicles/blitz_cab_interior/blitz_cab_interior.glb";
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(cab);
        let interior = fs::read(path).expect("Blitz interior");
        let builtins = [
            ("tank", BUILTIN_TANK_VEHICLE_TOML),
            ("transport_truck", BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML),
        ];
        for (name, text) in builtins.into_iter().chain(STOCK_TEAM_VEHICLE_DEFS) {
            let spec = to_vehicle_spec(&VehicleDefinition::parse_toml(text).expect(name));
            if name == "axis_tank" {
                // The Jagdpanther only ships in pak0. Its optic must clear the casemate roof.
                assert!(driver_eye(&spec).z > spec.hull_maxs.z);
                continue;
            }
            let models = models
                .iter()
                .find(|m| m.lod0_path == spec.model_path)
                .expect(name);
            assert_driver_view(&spec, &models.lod0_path, &models.lod0_bytes);
            assert_driver_view(&spec, &models.lod1_path, &models.lod1_bytes);
            if models.vehicle_type == VehicleType::TransportTruck {
                assert_driver_view(&spec, cab, &interior);
            }
        }
    }

    #[test]
    fn tank_and_truck_glbs_parse_with_seat_tags_and_lod_reduction() {
        let tank = build_tank_glbs().expect("build tank GLBs");
        let tank_lod0 =
            GlbScene::from_bytes(&tank.lod0_bytes, &GlbLimits::runtime_prop()).expect("tank lod0");
        let tank_lod1 =
            GlbScene::from_bytes(&tank.lod1_bytes, &GlbLimits::runtime_prop()).expect("tank lod1");
        let has_tag = |scene: &GlbScene, name: &str| scene.tags.iter().any(|t| t.name == name);
        assert!(has_tag(&tank_lod0, "tag_seat_driver"));
        assert!(has_tag(&tank_lod0, "tag_seat_top_mg"));
        assert!(has_tag(&tank_lod0, "tag_muzzle_cannon"));
        assert!(has_tag(&tank_lod0, "tag_muzzle_top_mg"));
        let lod0_verts: usize = tank_lod0.primitives.iter().map(|p| p.positions.len()).sum();
        let lod1_verts: usize = tank_lod1.primitives.iter().map(|p| p.positions.len()).sum();
        assert!(
            lod0_verts > lod1_verts,
            "LOD1 must reduce tank vertex count"
        );

        let truck = build_transport_truck_glbs().expect("build truck GLBs");
        let truck_lod0 = GlbScene::from_bytes(&truck.lod0_bytes, &GlbLimits::runtime_prop())
            .expect("truck lod0");
        let truck_lod1 = GlbScene::from_bytes(&truck.lod1_bytes, &GlbLimits::runtime_prop())
            .expect("truck lod1");
        for seat in TRANSPORT_TRUCK_SPEC.seats {
            assert!(
                has_tag(&truck_lod0, seat.tag_name),
                "missing truck seat tag {}",
                seat.tag_name
            );
        }
        let t_lod0_verts: usize = truck_lod0
            .primitives
            .iter()
            .map(|p| p.positions.len())
            .sum();
        let t_lod1_verts: usize = truck_lod1
            .primitives
            .iter()
            .map(|p| p.positions.len())
            .sum();
        assert!(
            t_lod0_verts > t_lod1_verts,
            "LOD1 must reduce truck vertex count"
        );
    }
}
