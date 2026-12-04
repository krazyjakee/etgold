//! Data-driven ETGold World (`.egw`) pack compilation and `.pk3` assembly (issue #140).
//!
//! When `pack.toml` defines a `[world]` table, [`assemble_world_pack`] validates all local asset
//! references, compiles the TrenchBroom `.map`, `EHF1` heightfield tiles, `col_*` prop collision
//! hulls (including stock-model proxies), and companion `.egwsurf` surfaces, and packages runtime
//! `.glb` props, LODs, splat maps, textures, shaders, levelshots, and `CREDITS.md` while skipping
//! Blender authoring sources (`.blend`, `.blend1`, ...).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use etgold_bsp::{
    EgwCommandMap, EgwHeightfieldTileData, EgwInstance, EgwLodEntry, EgwMaterialRef,
    EgwTerritoryRegion,
};

use crate::manifest::{
    DEFAULT_WORLD_LOD1_DISTANCE, Manifest, WorldInstanceSpec, WorldSpec, WorldTileSpec,
};
use crate::world::{HeightfieldTileInput, WorldCompileInput, compile_world_with_territories};
use crate::{Contents, ModkitError, SOURCE_DIR, collect_files, compile_manifest_models, io_err};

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

fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, ModkitError> {
    let meta = fs::metadata(path).map_err(io_err(path))?;
    if !meta.is_file() {
        return Err(ModkitError::Content(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    if meta.len() > max_bytes {
        return Err(ModkitError::Content(format!(
            "{} is {} bytes, over the {max_bytes}-byte limit",
            path.display(),
            meta.len()
        )));
    }
    fs::read(path).map_err(io_err(path))
}

fn load_tile_input(
    pack_dir: &Path,
    idx: usize,
    tile: &WorldTileSpec,
) -> Result<HeightfieldTileInput, ModkitError> {
    let at = |msg: String| ModkitError::Content(format!("[[world.tiles]] #{}: {msg}", idx + 1));
    if let Some(rel) = &tile.height_file {
        let full = pack_dir.join(rel);
        let bytes = read_bounded_file(&full, MAX_WORLD_SOURCE_BYTES)?;
        let decoded = EgwHeightfieldTileData::decode_ehf(&bytes)
            .map_err(|e| at(format!("invalid EHF1 file '{}': {e}", rel.display())))?;
        if decoded.width != decoded.height {
            return Err(at(format!(
                "EHF1 file '{}' must be square (got {}x{})",
                rel.display(),
                decoded.width,
                decoded.height
            )));
        }
        if let Some(res) = tile.resolution
            && res != decoded.width
        {
            return Err(at(format!(
                "resolution {res} conflicts with EHF1 header width {} in '{}'",
                decoded.width,
                rel.display()
            )));
        }
        if let Some(min_z) = tile.min_z
            && (min_z - decoded.min_z).abs() > 1e-4
        {
            return Err(at(format!(
                "min_z {min_z} conflicts with EHF1 header min_z {} in '{}'",
                decoded.min_z,
                rel.display()
            )));
        }
        if let Some(max_z) = tile.max_z
            && (max_z - decoded.max_z).abs() > 1e-4
        {
            return Err(at(format!(
                "max_z {max_z} conflicts with EHF1 header max_z {} in '{}'",
                decoded.max_z,
                rel.display()
            )));
        }
        return Ok(HeightfieldTileInput {
            origin_xy: tile.origin_xy,
            tile_size: tile.tile_size,
            min_z: decoded.min_z,
            max_z: decoded.max_z,
            resolution: decoded.width,
            samples: decoded.samples,
            surface_flags: tile.surface_flags,
            splat_path: tile.splat_path.clone(),
            material_layers: tile.material_layers.clone(),
        });
    }

    if let Some(flat_z) = tile.flat_height {
        let resolution = tile.resolution.unwrap_or(2);
        let min_z = tile.min_z.unwrap_or(flat_z);
        let max_z = tile.max_z.unwrap_or(flat_z);
        let sample = if max_z > min_z {
            let norm = ((flat_z - min_z) / (max_z - min_z)).clamp(0.0, 1.0);
            (norm * f32::from(u16::MAX)).round() as u16
        } else {
            0
        };
        let count = (resolution as usize)
            .checked_mul(resolution as usize)
            .ok_or_else(|| at("resolution sample count overflow".to_owned()))?;
        return Ok(HeightfieldTileInput {
            origin_xy: tile.origin_xy,
            tile_size: tile.tile_size,
            min_z,
            max_z,
            resolution,
            samples: vec![sample; count],
            surface_flags: tile.surface_flags,
            splat_path: tile.splat_path.clone(),
            material_layers: tile.material_layers.clone(),
        });
    }

    if let Some(samples) = &tile.samples {
        let resolution = tile
            .resolution
            .ok_or_else(|| at("samples requires resolution".to_owned()))?;
        let min_z = tile
            .min_z
            .ok_or_else(|| at("samples requires min_z".to_owned()))?;
        let max_z = tile
            .max_z
            .ok_or_else(|| at("samples requires max_z".to_owned()))?;
        return Ok(HeightfieldTileInput {
            origin_xy: tile.origin_xy,
            tile_size: tile.tile_size,
            min_z,
            max_z,
            resolution,
            samples: samples.clone(),
            surface_flags: tile.surface_flags,
            splat_path: tile.splat_path.clone(),
            material_layers: tile.material_layers.clone(),
        });
    }

    Err(at("missing height data source".to_owned()))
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

fn validate_world_asset_refs(
    pack_dir: &Path,
    world: &WorldSpec,
    contents: &Contents,
) -> Result<(), ModkitError> {
    if let Some(cm) = &world.command_map {
        let stock_ok = is_allowed_stock_path(cm, &world.allow_stock_paths);
        check_packaged_or_stock(pack_dir, "[world] command_map", cm, contents, stock_ok)?;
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

    Ok(())
}

/// Compiles and assembles all `.pk3` entries for a `[world]` pack without writing to disk.
pub(crate) fn assemble_world_pack(
    pack_dir: &Path,
    manifest: &Manifest,
    world: &WorldSpec,
) -> Result<Contents, ModkitError> {
    let mut contents = Contents::default();
    compile_manifest_models(pack_dir, manifest, &mut contents)?;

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

    // Compile-time-only inputs are never copied verbatim even if stored under `src/`.
    let mut compile_only_paths = BTreeSet::new();
    if let Some(map_rel) = &world.trenchbroom_map {
        compile_only_paths.insert(clean_pack_path(pack_dir, map_rel));
    }
    for tile in &world.tiles {
        if let Some(hf_rel) = &tile.height_file {
            compile_only_paths.insert(clean_pack_path(pack_dir, hf_rel));
        }
    }
    for proxy_rel in world.collision_proxies.values() {
        let full = clean_pack_path(pack_dir, proxy_rel);
        let used_as_runtime = src_vfs_lower(&full, &src_root)
            .is_some_and(|vfs| referenced_models.contains(&vfs));
        if !used_as_runtime {
            compile_only_paths.insert(full);
        }
    }
    for model in &manifest.model {
        let full = clean_pack_path(pack_dir, &model.src);
        let used_as_runtime = src_vfs_lower(&full, &src_root)
            .is_some_and(|vfs| referenced_models.contains(&vfs));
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
    }

    validate_world_asset_refs(pack_dir, world, &contents)?;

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

    let mut heightfields = Vec::with_capacity(world.tiles.len());
    for (idx, tile) in world.tiles.iter().enumerate() {
        heightfields.push(load_tile_input(pack_dir, idx, tile)?);
    }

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
    for inst in &world.instances {
        if !inst.model.to_ascii_lowercase().ends_with(".glb")
            || model_sources.contains_key(&inst.model)
        {
            continue;
        }
        let lower = inst.model.to_ascii_lowercase();
        if let Some(disk_path) = src_disk_by_lower.get(&lower)
            && src_root.join(&inst.model) != *disk_path
        {
            let bytes = read_bounded_file(disk_path, MAX_WORLD_SOURCE_BYTES)?;
            model_sources.insert(inst.model.clone(), bytes);
        }
    }

    let instances: Vec<EgwInstance> = world.instances.iter().map(to_egw_instance).collect();
    let command_map = match (
        &world.command_map,
        world.command_map_mins,
        world.command_map_maxs,
    ) {
        (Some(image_path), Some(world_mins_xy), Some(world_maxs_xy)) => Some(EgwCommandMap {
            image_path: image_path.clone(),
            world_mins_xy,
            world_maxs_xy,
        }),
        _ => None,
    };
    let materials: Vec<EgwMaterialRef> = world
        .materials
        .iter()
        .map(|m| EgwMaterialRef {
            name: m.name.clone(),
            ktx2_path: m.ktx2_path.clone(),
            fallback_path: m.fallback_path.clone(),
            normal_ktx2_path: m.normal_ktx2_path.clone(),
            normal_fallback_path: m.normal_fallback_path.clone(),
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
            is_hq_team: t.is_hq_team.as_deref().map(|s| s.trim().to_ascii_lowercase()),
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

    let input = WorldCompileInput {
        name: world.map.clone(),
        trenchbroom_map,
        heightfields,
        instances,
        sun: world.sun.to_egw(),
        command_map,
        materials,
        generate_preview_glb: world.generate_preview_glb,
        model_sources,
        model_search_dirs,
    };

    let compiled = compile_world_with_territories(&input, &extra_territories, &extra_links)
        .map_err(ModkitError::Content)?;

    contents.add(
        format!("maps/{}.egw", world.map),
        compiled.manifest_toml.into_bytes(),
        "compiled .egw manifest",
    )?;
    for (path, bytes) in compiled.heightfield_files {
        contents.add(path, bytes, "compiled heightfield tile")?;
    }
    for (path, bytes) in compiled.extra_files {
        contents.add(path, bytes, "compiled world companion")?;
    }

    Ok(contents)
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
        let egw = EgwManifest::parse(egw_text).expect("valid egw");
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
}
