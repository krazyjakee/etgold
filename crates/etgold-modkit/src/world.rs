//! ETGold World (`.egw`) map compiler and original **Tank Arena** test map generator (issue #52).
//!
//! Compiles TrenchBroom `.map` files (brushes, `col_*` hulls, inline `*N` models, entities),
//! 16-bit heightfield tiles (`EHF1`), and glTF prop placements into a validated `.egw` manifest,
//! terrain preview `.glb`, and optional `.pk3` archive.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwCommandMap, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwInlineModel, EgwInstance, EgwManifest, EgwMaterialRef,
    EgwProbeVolume, EgwSunLight,
};
use etgold_physics::{CONTENTS_SOLID, SURF_GRASS, SURF_GRAVEL};
use glam::Vec3;

use crate::trenchbroom::{MapBrush, MapEntity, build_terrain_preview_glb, parse_trenchbroom_map};
use crate::vehicles::build_all_vehicle_glbs;
use crate::{BuildReport, ModkitError, write_pk3};

/// Source heightfield input for [`compile_world`].
#[derive(Debug, Clone)]
pub struct HeightfieldTileInput {
    /// World-space XY origin (`[x, y]`) in Z-up Quake units.
    pub origin_xy: [f32; 2],
    /// Side length of this square tile in Quake units.
    pub tile_size: f32,
    /// Minimum Z elevation mapped to `0`.
    pub min_z: f32,
    /// Maximum Z elevation mapped to `u16::MAX`.
    pub max_z: f32,
    /// Sample grid resolution along X and Y (`resolution * resolution` samples).
    pub resolution: u32,
    /// 16-bit height samples in row-major order.
    pub samples: Vec<u16>,
    /// Combined `SURF_*` flags reported on terrain hits.
    pub surface_flags: u32,
    /// Optional splat mask VFS path.
    pub splat_path: Option<String>,
    /// Ordered terrain splat material layers.
    pub material_layers: Vec<String>,
}

/// Complete compilation inputs for [`compile_world`].
#[derive(Debug, Clone)]
pub struct WorldCompileInput {
    /// Map stem (e.g. `"tank_arena"`).
    pub name: String,
    /// Optional TrenchBroom `.map` source text (for `col_*` hulls, inline `*N` models, entities).
    pub trenchbroom_map: Option<String>,
    /// Heightfield terrain tiles to encode as `EHF1`.
    pub heightfields: Vec<HeightfieldTileInput>,
    /// Static glTF 2.0 prop instances.
    pub instances: Vec<EgwInstance>,
    /// Directional sun light parameters.
    pub sun: EgwSunLight,
    /// Optional command map projection.
    pub command_map: Option<EgwCommandMap>,
    /// Material references (KTX2 BC7/BC5 + TGA/PNG/JPG fallback).
    pub materials: Vec<EgwMaterialRef>,
    /// Whether to emit a TrenchBroom terrain preview `.glb` for the first heightfield tile.
    pub generate_preview_glb: bool,
}

/// Compiled `.egw` world output ready to write to disk or package into a `.pk3`.
#[derive(Debug, Clone)]
pub struct CompiledWorld {
    /// Validated `.egw` manifest.
    pub manifest: EgwManifest,
    /// Canonical TOML serialization of `maps/<name>.egw`.
    pub manifest_toml: String,
    /// Encoded `EHF1` binary heightfield files `(vfs_path, bytes)`.
    pub heightfield_files: Vec<(String, Vec<u8>)>,
    /// Additional original VFS assets packaged with the world (e.g. vehicle `.glb` models).
    pub extra_files: Vec<(String, Vec<u8>)>,
    /// Optional TrenchBroom terrain preview `.glb` bytes.
    pub preview_glb: Option<Vec<u8>>,
}

/// Compile a [`WorldCompileInput`] into a validated [`CompiledWorld`].
pub fn compile_world(input: &WorldCompileInput) -> Result<CompiledWorld, String> {
    let map_name = input.name.trim();
    if map_name.is_empty()
        || map_name.contains('/')
        || map_name.contains('\\')
        || map_name.contains("..")
    {
        return Err(format!("invalid map name '{map_name}'"));
    }

    let mut collision_brushes = Vec::new();
    let mut inline_models = Vec::new();
    let mut entity_blocks = Vec::new();
    let mut world_mins = Vec3::splat(f32::INFINITY);
    let mut world_maxs = Vec3::splat(f32::NEG_INFINITY);

    if let Some(ref map_text) = input.trenchbroom_map {
        let entities = parse_trenchbroom_map(map_text)?;
        for (ent_idx, ent) in entities.iter().enumerate() {
            let is_worldspawn = ent
                .properties
                .get("classname")
                .is_some_and(|c| c.eq_ignore_ascii_case("worldspawn"))
                || ent_idx == 0;

            if is_worldspawn {
                for brush in &ent.brushes {
                    let compiled = map_brush_to_egw(brush);
                    world_mins = world_mins.min(Vec3::from_array(compiled.mins));
                    world_maxs = world_maxs.max(Vec3::from_array(compiled.maxs));
                    collision_brushes.push(compiled);
                }
                entity_blocks.push(format_entity_block(ent, None));
            } else if !ent.brushes.is_empty() {
                let model_idx = inline_models.len() + 1;
                let mut m_mins = Vec3::splat(f32::INFINITY);
                let mut m_maxs = Vec3::splat(f32::NEG_INFINITY);
                let mut brushes = Vec::with_capacity(ent.brushes.len());
                for brush in &ent.brushes {
                    let compiled = map_brush_to_egw(brush);
                    m_mins = m_mins.min(Vec3::from_array(compiled.mins));
                    m_maxs = m_maxs.max(Vec3::from_array(compiled.maxs));
                    brushes.push(compiled);
                }
                if !m_mins.is_finite() || !m_maxs.is_finite() {
                    m_mins = Vec3::ZERO;
                    m_maxs = Vec3::ZERO;
                }
                world_mins = world_mins.min(m_mins);
                world_maxs = world_maxs.max(m_maxs);
                inline_models.push(EgwInlineModel {
                    mins: m_mins.to_array(),
                    maxs: m_maxs.to_array(),
                    brushes,
                });
                entity_blocks.push(format_entity_block(ent, Some(model_idx)));
            } else {
                entity_blocks.push(format_entity_block(ent, None));
            }
        }
    }

    let mut tiles = Vec::with_capacity(input.heightfields.len());
    let mut heightfield_files = Vec::with_capacity(input.heightfields.len());
    let mut preview_glb = None;

    for (idx, hf) in input.heightfields.iter().enumerate() {
        let expected_samples = (hf.resolution as usize)
            .checked_mul(hf.resolution as usize)
            .ok_or_else(|| "heightfield sample count overflow".to_owned())?;
        if hf.samples.len() != expected_samples {
            return Err(format!(
                "heightfield tile {idx} expected {expected_samples} samples, got {}",
                hf.samples.len()
            ));
        }
        let tile_data = EgwHeightfieldTileData {
            width: hf.resolution,
            height: hf.resolution,
            min_z: hf.min_z,
            max_z: hf.max_z,
            samples: hf.samples.clone(),
        };
        let encoded = tile_data.encode_ehf();
        let height_path = format!("maps/{map_name}/tile_{idx}.ehf");
        heightfield_files.push((height_path.clone(), encoded));

        world_mins = world_mins.min(Vec3::new(hf.origin_xy[0], hf.origin_xy[1], hf.min_z));
        world_maxs = world_maxs.max(Vec3::new(
            hf.origin_xy[0] + hf.tile_size,
            hf.origin_xy[1] + hf.tile_size,
            hf.max_z + 1024.0,
        ));

        if input.generate_preview_glb && preview_glb.is_none() {
            preview_glb = Some(build_terrain_preview_glb(
                hf.resolution,
                hf.resolution,
                hf.min_z,
                hf.max_z,
                &hf.samples,
                hf.origin_xy,
                hf.tile_size,
            )?);
        }

        tiles.push(EgwHeightfieldTile {
            origin_xy: hf.origin_xy,
            tile_size: hf.tile_size,
            resolution: hf.resolution,
            min_z: hf.min_z,
            max_z: hf.max_z,
            height_path,
            splat_path: hf.splat_path.clone(),
            surface_flags: hf.surface_flags,
            material_layers: hf.material_layers.clone(),
        });
    }

    if !world_mins.is_finite() || !world_maxs.is_finite() {
        world_mins = Vec3::new(-1024.0, -1024.0, -256.0);
        world_maxs = Vec3::new(1024.0, 1024.0, 1024.0);
    }

    let probe_volume = Some(EgwProbeVolume {
        mins: world_mins.to_array(),
        maxs: world_maxs.to_array(),
        cell_size: [1024.0, 1024.0, 512.0],
        probe_data_path: None,
    });

    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        name: map_name.to_owned(),
        world_mins: world_mins.to_array(),
        world_maxs: world_maxs.to_array(),
        navmesh_path: None,
        entity_string: entity_blocks.join("\n"),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: input.sun.clone(),
        probe_volume,
        command_map: input.command_map.clone(),
        tiles,
        instances: input.instances.clone(),
        collision_brushes,
        inline_models,
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: input.materials.clone(),
    };

    let manifest_toml = manifest
        .to_manifest_string()
        .map_err(|e| format!("failed to serialize .egw manifest: {e}"))?;
    // Re-parse through the bounded runtime parser to guarantee every cap & coordinate bound holds.
    let validated = EgwManifest::parse(&manifest_toml)
        .map_err(|e| format!("compiled .egw manifest failed validation: {e}"))?;

    Ok(CompiledWorld {
        manifest: validated,
        manifest_toml,
        heightfield_files,
        extra_files: Vec::new(),
        preview_glb,
    })
}

/// Package a [`CompiledWorld`] into a deterministic `.pk3` archive (`maps/<name>.egw`, `EHF1`
/// heightfields, and any bundled original assets such as vehicle `.glb` models).
pub fn write_compiled_world_pk3(
    world: &CompiledWorld,
    out_pk3: &Path,
) -> Result<BuildReport, ModkitError> {
    let mut files = BTreeMap::new();
    files.insert(
        format!("maps/{}.egw", world.manifest.name),
        world.manifest_toml.as_bytes().to_vec(),
    );
    for (path, bytes) in &world.heightfield_files {
        files.insert(path.clone(), bytes.clone());
    }
    for (path, bytes) in &world.extra_files {
        files.insert(path.clone(), bytes.clone());
    }
    if let Some(parent) = out_pk3.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| ModkitError::Io {
            path: parent.to_owned(),
            source,
        })?;
    }
    write_pk3(out_pk3, &files)?;
    Ok(BuildReport {
        pk3: out_pk3.to_owned(),
        entries: files.into_keys().collect(),
    })
}

/// Built-in procedurally generated ETGold Worlds that `etgold-modkit build` compiles from a
/// map directory without a `pack.toml` (e.g. `maps/tank_arena`).
pub const BUILTIN_WORLDS: &[&str] = &["tank_arena"];

/// Compile the built-in world named by `pack_dir`'s last path component into
/// `<out_dir>/<name>.pk3`; `None` when `pack_dir` does not name a built-in world.
pub fn build_builtin_world(
    pack_dir: &Path,
    out_dir: &Path,
) -> Option<Result<BuildReport, ModkitError>> {
    let name = pack_dir.file_name()?.to_str()?;
    if !BUILTIN_WORLDS.contains(&name) {
        return None;
    }
    let compiled = match name {
        "tank_arena" => compile_tank_arena(),
        _ => return None,
    };
    Some(
        compiled.map_err(ModkitError::Content).and_then(|world| {
            write_compiled_world_pk3(&world, &out_dir.join(format!("{name}.pk3")))
        }),
    )
}

/// Procedurally generate the original **Tank Arena** ETGold World (`.egw`) test map geometry
/// (issue #52 / plan §7b.1):
///
/// - Open `32,768 × 32,768` id-unit (`±16,384`, ~1 km × 1 km) bowl with surrounding perimeter
///   hills, rolling central combat ridges (hull-down defilades), smooth drivable ramps, axial
///   vehicle lanes, opposing Axis (west) and Allies (east) motor pools, convex cover bunkers, and
///   spawn entities ready for Phase 4 on-foot validation and Phase 4b drivable vehicles (#58).
pub fn compile_tank_arena() -> Result<CompiledWorld, String> {
    const RES: u32 = 129;
    const HALF: f32 = 16_384.0;
    const TILE_SIZE: f32 = HALF * 2.0;
    const MIN_Z: f32 = -128.0;
    const MAX_Z: f32 = 1024.0;

    let mut samples = Vec::with_capacity((RES * RES) as usize);
    for iy in 0..RES {
        let v = iy as f32 / (RES - 1) as f32;
        let wy = -HALF + v * TILE_SIZE;
        for ix in 0..RES {
            let u = ix as f32 / (RES - 1) as f32;
            let wx = -HALF + u * TILE_SIZE;
            let z = tank_arena_height(wx, wy).clamp(MIN_Z, MAX_Z);
            let norm = ((z - MIN_Z) / (MAX_Z - MIN_Z)).clamp(0.0, 1.0);
            samples.push((norm * f32::from(u16::MAX)).round() as u16);
        }
    }

    let tile = HeightfieldTileInput {
        origin_xy: [-HALF, -HALF],
        tile_size: TILE_SIZE,
        min_z: MIN_Z,
        max_z: MAX_Z,
        resolution: RES,
        samples,
        surface_flags: SURF_GRAVEL | SURF_GRASS,
        splat_path: None,
        material_layers: vec![
            "terrain/tank_arena_dirt".to_owned(),
            "terrain/tank_arena_grass".to_owned(),
            "terrain/tank_arena_rock".to_owned(),
        ],
    };

    // Original convex cover structures, motor-pool concrete pads, and spawn/vehicle entities.
    let map_source = build_tank_arena_trenchbroom_map();

    let input = WorldCompileInput {
        name: "tank_arena".to_owned(),
        trenchbroom_map: Some(map_source),
        heightfields: vec![tile],
        instances: Vec::new(),
        sun: EgwSunLight {
            direction: [-0.45, -0.35, -0.82],
            color: [1.0, 0.96, 0.88],
            intensity: 3.2,
            ambient: [0.22, 0.26, 0.32],
        },
        command_map: Some(EgwCommandMap {
            image_path: "levelshots/tank_arena_cc.tga".to_owned(),
            world_mins_xy: [-HALF, -HALF],
            world_maxs_xy: [HALF, HALF],
        }),
        materials: vec![
            EgwMaterialRef {
                name: "terrain/tank_arena_dirt".to_owned(),
                ktx2_path: Some("textures/tank_arena/dirt.ktx2".to_owned()),
                fallback_path: "textures/tank_arena/dirt.tga".to_owned(),
                normal_ktx2_path: Some("textures/tank_arena/dirt_n.ktx2".to_owned()),
                normal_fallback_path: Some("textures/tank_arena/dirt_n.tga".to_owned()),
            },
            EgwMaterialRef {
                name: "terrain/tank_arena_grass".to_owned(),
                ktx2_path: Some("textures/tank_arena/grass.ktx2".to_owned()),
                fallback_path: "textures/tank_arena/grass.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
            },
        ],
        generate_preview_glb: true,
    };

    let mut compiled = compile_world(&input)?;
    compiled.extra_files.push((
        "scripts/tank_arena.arena".to_owned(),
        TANK_ARENA_ARENA_SCRIPT.as_bytes().to_vec(),
    ));
    for bundle in build_all_vehicle_glbs()? {
        compiled
            .extra_files
            .push((bundle.lod0_path, bundle.lod0_bytes));
        compiled
            .extra_files
            .push((bundle.lod1_path, bundle.lod1_bytes));
    }
    Ok(compiled)
}

/// W:ET / ET:Legacy `.arena` metadata bundled in `tank_arena.pk3` so `etgold-ded` map voting
/// (`GT_WOLF_MAPVOTE` and `callvote map tank_arena`) and the client debriefing UI show the map's
/// display name and briefing.
const TANK_ARENA_ARENA_SCRIPT: &str = "{\n\
    map             \"tank_arena\"\n\
    longname        \"Tank Arena\"\n\
    type            \"wolfmp wolfsw wolflms\"\n\
    timelimit       20\n\
    axisRespawnTime     15\n\
    alliedRespawnTime   15\n\
    briefing        \"ETGold large-scale armored proving ground with opposing Axis and Allies motor pools, hull-down ridges, and drivable tanks and transport trucks.\"\n\
    axiswintext     \"Axis armor controls the arena.\"\n\
    alliedwintext   \"Allied armor controls the arena.\"\n\
    mapposition_x   500\n\
    mapposition_y   500\n\
}\n";

/// Deterministic Z-up elevation function for the original **Tank Arena** bowl.
#[must_use]
pub fn tank_arena_height(x: f32, y: f32) -> f32 {
    const HALF: f32 = 16_384.0;
    let nx = x / HALF; // -1..1
    let ny = y / HALF; // -1..1
    let radial = (nx * nx + ny * ny).sqrt();

    // Bowl rim rises smoothly near the arena perimeter (`r > 0.72`).
    let rim = if radial > 0.72 {
        let t = ((radial - 0.72) / 0.28).clamp(0.0, 1.0);
        t * t * 760.0
    } else {
        0.0
    };

    // Two hull-down north/south combat ridges with gentle drivable slopes (~8-12 degrees) and an
    // open central east-west vehicle highway around `y = 0`.
    let highway_flatten = (y.abs() / 1600.0).clamp(0.0, 1.0);
    let ridges = 96.0
        * (nx * std::f32::consts::TAU).cos()
        * (ny * std::f32::consts::PI).sin().abs()
        * highway_flatten;

    // Gentle central ramp mound at `(0, 0)` for on-foot & vehicle elevation testing.
    let center_r = (x * x + y * y).sqrt();
    let center_ramp = if center_r < 2400.0 {
        let t = 1.0 - (center_r / 2400.0);
        t * 144.0
    } else {
        0.0
    };

    let raw_height = (rim + ridges + center_ramp).clamp(-64.0, 960.0);

    // Smoothly flatten opposing Axis (west) and Allies (east) motor pools to z = 0 with a
    // 1024-unit graded apron so vehicles never encounter cliff steps leaving the staging pads.
    let pool_blend = |px: f32| -> f32 {
        let dx = (px.abs() - 1_400.0).max(0.0);
        let dy = (y.abs() - 1_800.0).max(0.0);
        let dist = (dx * dx + dy * dy).sqrt();
        let t = (dist / 1_024.0).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let motor_pool_mask = pool_blend(x + 9_900.0).min(pool_blend(x - 9_900.0));
    raw_height * motor_pool_mask
}

fn build_tank_arena_trenchbroom_map() -> String {
    let mut out = String::new();
    out.push_str("// Original ETGold Tank Arena test map geometry (issue #52)\n{\n");
    out.push_str("\"classname\" \"worldspawn\"\n");
    out.push_str("\"message\" \"Tank Arena\"\n");
    // Four symmetrical concrete cover walls around the central arena & motor pools.
    for (cx, cy, hx, hy, z0, z1) in [
        (-2800.0, 1200.0, 256.0, 64.0, -32.0, 128.0),
        (2800.0, -1200.0, 256.0, 64.0, -32.0, 128.0),
        (-9600.0, 1800.0, 512.0, 64.0, -32.0, 160.0),
        (9600.0, -1800.0, 512.0, 64.0, -32.0, 160.0),
    ] {
        push_axis_box_brush(
            &mut out,
            [cx - hx, cy - hy, z0],
            [cx + hx, cy + hy, z1],
            "textures/common/col_concrete",
        );
    }
    out.push_str("}\n");

    // Opposing motor-pool player spawns + deathmatch spawns + Phase 4b vehicle spawn markers.
    for (classname, x, y, z, angle) in [
        ("team_CTF_redspawn", -10_000, -400, 32, 0),
        ("team_CTF_redspawn", -10_000, 400, 32, 0),
        ("team_CTF_bluespawn", 10_000, -400, 32, 180),
        ("team_CTF_bluespawn", 10_000, 400, 32, 180),
        ("info_player_deathmatch", -9_600, 0, 32, 0),
        ("info_player_deathmatch", 9_600, 0, 32, 180),
        ("info_player_intermission", 0, -4_800, 640, 90),
    ] {
        out.push_str(&format!(
            "{{\n\"classname\" \"{classname}\"\n\"origin\" \"{x} {y} {z}\"\n\
             \"angle\" \"{angle}\"\n}}\n"
        ));
    }

    for (vtype, team, x, y, z, angle) in [
        ("tank", "axis", -9_200, -800, 4, 0),
        ("transport_truck", "axis", -9_200, 800, 4, 0),
        ("tank", "allies", 9_200, -800, 4, 180),
        ("transport_truck", "allies", 9_200, 800, 4, 180),
    ] {
        out.push_str(&format!(
            "{{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"{vtype}\"\n\
             \"team\" \"{team}\"\n\"origin\" \"{x} {y} {z}\"\n\"angle\" \"{angle}\"\n}}\n"
        ));
    }

    out
}

fn push_axis_box_brush(out: &mut String, mins: [f32; 3], maxs: [f32; 3], shader: &str) {
    let [x0, y0, z0] = mins;
    let [x1, y1, z1] = maxs;
    out.push_str("{\n");
    // Outward normal convention `(p2 - p0).cross(p1 - p0)`:
    // +X (x = x1)
    out.push_str(&format!(
        "( {x1} {y0} {z0} ) ( {x1} {y0} {z1} ) ( {x1} {y1} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    // -X (x = x0)
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x0} {y1} {z0} ) ( {x0} {y0} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    // +Y (y = y1)
    out.push_str(&format!(
        "( {x0} {y1} {z0} ) ( {x1} {y1} {z0} ) ( {x0} {y1} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    // -Y (y = y0)
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x0} {y0} {z1} ) ( {x1} {y0} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    // +Z (z = z1)
    out.push_str(&format!(
        "( {x0} {y0} {z1} ) ( {x0} {y1} {z1} ) ( {x1} {y0} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    // -Z (z = z0)
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x1} {y0} {z0} ) ( {x0} {y1} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    out.push_str("}\n");
}

fn map_brush_to_egw(brush: &MapBrush) -> EgwCollisionBrush {
    let planes = brush
        .planes
        .iter()
        .map(|p| EgwBrushPlane {
            normal: p.normal.to_array(),
            dist: p.dist,
            surface_flags: 0,
        })
        .collect();
    EgwCollisionBrush {
        mins: brush.mins.to_array(),
        maxs: brush.maxs.to_array(),
        contents: CONTENTS_SOLID,
        planes,
    }
}

fn format_entity_block(ent: &MapEntity, inline_model_idx: Option<usize>) -> String {
    let mut s = String::from("{\n");
    for (k, v) in &ent.properties {
        s.push_str(&format!("\"{k}\" \"{v}\"\n"));
    }
    if let Some(idx) = inline_model_idx {
        s.push_str(&format!("\"model\" \"*{idx}\"\n"));
    }
    s.push('}');
    s
}

#[cfg(test)]
mod tests {
    use etgold_models::{GlbLimits, GlbScene};
    use etgold_physics::{
        EgwCollisionWorld, EgwHeightfieldData, PmoveConfig, PmoveInput, PmovePlayerState,
        VehicleMoveInput, VehicleMoveState, VehicleType, VmoveConfig, pmove, vmove,
    };

    use super::*;

    #[test]
    fn builtin_world_dirs_compile_to_a_named_pk3_and_others_are_left_to_packs() {
        let out = std::env::temp_dir().join(format!(
            "etgold-modkit-builtin-world-{}",
            std::process::id()
        ));
        let report = build_builtin_world(Path::new("maps/tank_arena"), &out)
            .expect("tank_arena is built in")
            .expect("compiles");
        assert_eq!(report.pk3, out.join("tank_arena.pk3"));
        assert!(report.pk3.is_file());
        assert!(report.entries.iter().any(|e| e == "maps/tank_arena.egw"));
        assert!(
            report
                .entries
                .iter()
                .any(|e| e == "scripts/tank_arena.arena")
        );
        assert!(
            report
                .entries
                .iter()
                .any(|e| e == "models/vehicles/tank_lod0.glb")
        );
        assert!(build_builtin_world(Path::new("mods/xmas"), &out).is_none());
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn tank_arena_compiles_validates_and_matches_server_client_pmove_parity() {
        let compiled = compile_tank_arena().expect("compile Tank Arena");
        assert_eq!(compiled.manifest.name, "tank_arena");
        assert_eq!(compiled.manifest.tiles.len(), 1);
        assert_eq!(compiled.manifest.collision_brushes.len(), 4);
        assert!(!compiled.manifest.exceeds_recommended_bounds());

        // Preview GLB must be a valid glTF 2.0 binary with POSITION min/max.
        let preview = compiled.preview_glb.as_ref().expect("preview GLB");
        let glb_scene =
            GlbScene::from_bytes(preview, &GlbLimits::default()).expect("valid preview GLB");
        assert!(!glb_scene.primitives.is_empty());

        // Decode EHF1 tile and build two independent EgwCollisionWorld instances (server + client).
        let tile_meta = compiled.manifest.tiles[0].clone();
        let tile_data = EgwHeightfieldTileData::decode_ehf(&compiled.heightfield_files[0].1)
            .expect("decode EHF1");
        let server_world = EgwCollisionWorld::from_manifest(
            &compiled.manifest,
            vec![EgwHeightfieldData::new(
                tile_meta.clone(),
                tile_data.clone(),
            )],
        );
        let client_world = EgwCollisionWorld::from_manifest(
            &compiled.manifest,
            vec![EgwHeightfieldData::new(tile_meta, tile_data)],
        );

        // Simulate walking across the flat motor pool toward the central ramp on both worlds.
        let mut server_ps = PmovePlayerState {
            origin: Vec3::new(-9_600.0, 0.0, 48.0),
            command_time: 0,
            ..Default::default()
        };
        let mut client_ps = server_ps.clone();
        let cfg = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..Default::default()
        };

        for step in 1..=60 {
            let input = PmoveInput {
                server_time: step * 16,
                forward_move: 127,
                ..Default::default()
            };
            pmove(&mut server_ps, &input, &server_world, &cfg);
            pmove(&mut client_ps, &input, &client_world, &cfg);
        }

        // Server authority and client prediction must stay bit-identical on Tank Arena terrain.
        assert_eq!(server_ps.origin, client_ps.origin);
        assert_eq!(server_ps.velocity, client_ps.velocity);
        assert!(
            server_ps.origin.x > -9_500.0,
            "player should walk forward across Tank Arena motor pool, got {:?}",
            server_ps.origin
        );
        assert!(
            server_ps.origin.z > 10.0 && server_ps.origin.z < 64.0,
            "player should stand on Tank Arena ground, got z={}",
            server_ps.origin.z
        );
    }

    #[test]
    fn tank_arena_bundles_vehicle_glbs_and_matches_vmove_parity() {
        let compiled = compile_tank_arena().expect("compile Tank Arena");
        let arena_files: Vec<_> = compiled
            .extra_files
            .iter()
            .filter(|(path, _)| path == "scripts/tank_arena.arena")
            .collect();
        assert_eq!(arena_files.len(), 1);
        let arena_text = std::str::from_utf8(&arena_files[0].1).expect("utf8 arena script");
        assert!(arena_text.contains("\"tank_arena\""));

        let glb_files: Vec<_> = compiled
            .extra_files
            .iter()
            .filter(|(path, _)| path.ends_with(".glb"))
            .collect();
        assert_eq!(glb_files.len(), 4);
        assert_eq!(compiled.extra_files.len(), 5);
        for (path, bytes) in glb_files {
            let scene = GlbScene::from_bytes(bytes, &GlbLimits::runtime_prop())
                .unwrap_or_else(|e| panic!("invalid vehicle GLB {path}: {e}"));
            assert!(!scene.primitives.is_empty());
        }

        let tile_meta = compiled.manifest.tiles[0].clone();
        let tile_data = EgwHeightfieldTileData::decode_ehf(&compiled.heightfield_files[0].1)
            .expect("decode EHF1");
        let server_world = EgwCollisionWorld::from_manifest(
            &compiled.manifest,
            vec![EgwHeightfieldData::new(
                tile_meta.clone(),
                tile_data.clone(),
            )],
        );
        let client_world = EgwCollisionWorld::from_manifest(
            &compiled.manifest,
            vec![EgwHeightfieldData::new(tile_meta, tile_data)],
        );

        let mut server_tank =
            VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(-9_200.0, -800.0, 24.0), 0.0, 0);
        let mut client_tank = server_tank.clone();
        let vcfg = VmoveConfig::default();

        for step in 1..=80 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 127,
                right_move: if step > 40 { 32 } else { 0 },
                up_move: 0,
                driver_aim_angles: Vec3::new(-6.0, 15.0, 0.0),
                has_driver: true,
                top_gunner_aim_angles: Some(Vec3::new(-10.0, 30.0, 0.0)),
            };
            vmove(&mut server_tank, &input, &server_world, 512, &vcfg);
            vmove(&mut client_tank, &input, &client_world, 512, &vcfg);
        }

        assert_eq!(server_tank, client_tank);
        // 80 x 16 ms from rest: the tank accelerates to ~220 u/s and covers ~130 units.
        assert!(
            server_tank.origin.x > -9_100.0 && server_tank.velocity.x > 100.0,
            "tank should drive forward out of the motor pool, got {:?} / {:?}",
            server_tank.origin,
            server_tank.velocity
        );
    }
}
