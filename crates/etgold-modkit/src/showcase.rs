//! Procedural 128-player showcase ETGold World (`.egw`) generator: **Iron Valley**.
//!
//! Produces a 100% original, deterministic `49,152 × 49,152` Quake-unit battlefield (`±24,576`,
//! `4 × 4` tiled `12,288 × 12,288` `EHF1` heightfields at `193 × 193`, 64-unit spacing).
//! ETGold clients always mount `pak0.pk3`: stock assets are referenced by VFS path only, never
//! copied into the pack, and the build never reads them (see `showcase/stock.rs`).

mod audio_script;
mod dressing;
mod map_brushes;
mod props;
mod scatter;
mod spawns;
mod stock;
mod terrain;
#[cfg(test)]
mod tests;
mod textures;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use etgold_bsp::{
    EgwCommandMap, EgwGrassLayer, EgwInstance, EgwLodEntry, EgwMaterialRef, EgwSunLight,
};
use etgold_physics::{SURF_GRASS, SURF_GRAVEL};
use glam::Vec2;

use self::audio_script::{SPEAKER_SCRIPT_PATH, build_speaker_script};
use self::props::PropKind;
use self::scatter::Scattered;
use self::spawns::{Layout, build_map_source};
use self::terrain::{GRID_N, Terrain};
use crate::ModkitError;
use crate::vehicles::build_all_vehicle_glbs;
use crate::world::{
    CompiledWorld, HeightfieldTileInput, WorldCompileInput, compile_world, write_compiled_world_pk3,
};

/// Map stem for the 128-player showcase world.
pub const IRON_VALLEY_MAP_NAME: &str = "iron_valley";
/// Half-extent of the `49,152 × 49,152` Quake-unit battlefield (`[-24576, +24576]`).
pub const IRON_VALLEY_HALF_EXTENT: f32 = 24_576.0;
/// Heightfield tiles per axis (`4 × 4` grid).
pub const IRON_VALLEY_TILES_PER_AXIS: usize = 4;
/// Side length of each tile in the `4 × 4` heightfield grid (`12,288 × 12,288`).
pub const IRON_VALLEY_TILE_SIZE: f32 = 12_288.0;
/// Sample resolution per tile axis (`193 × 193` = `64`-unit grid spacing).
pub const IRON_VALLEY_TILE_RES: u32 = 193;
/// Minimum heightfield Z elevation mapped to `0`.
pub const IRON_VALLEY_MIN_Z: f32 = -512.0;
/// Maximum heightfield Z elevation mapped to `u16::MAX`.
pub const IRON_VALLEY_MAX_Z: f32 = 3_584.0;

const COMMAND_MAP_PATH: &str = "levelshots/iron_valley_cc.tga";
const GRASS_MAP_PATH: &str = "maps/iron_valley/grass_map.tga";

const IRON_VALLEY_ARENA_SCRIPT: &str = "{\n\
    map             \"iron_valley\"\n\
    longname        \"Iron Valley\"\n\
    type            \"wolfmp wolfsw wolflms\"\n\
    timelimit       45\n\
    axisRespawnTime     20\n\
    alliedRespawnTime   20\n\
    briefing        \"128-player ETGold Native showcase: a 49,152-unit river valley of rolling hills, forests and ridges. Fight from the HQ plateaus through Westbrook, Kesselfeld, Hollow Farm and Eastvale, across the three Millford bridges, for Radar Hill and the Rail Depot. Tanks and trucks on every road.\"\n\
    axiswintext     \"Axis forces secured Iron Valley.\"\n\
    alliedwintext   \"Allied forces liberated Iron Valley.\"\n\
    mapposition_x   500\n\
    mapposition_y   500\n\
}\n";

static TERRAIN: OnceLock<Terrain> = OnceLock::new();

fn iron_valley_terrain() -> &'static Terrain {
    TERRAIN.get_or_init(terrain::build_terrain)
}

/// Deterministic Z-up ground height of **Iron Valley** at world `(x, y)`.
#[must_use]
pub fn iron_valley_height(x: f32, y: f32) -> f32 {
    iron_valley_terrain().height.sample(x, y)
}

/// Compile the original 128-player **Iron Valley** showcase world (`.egw`).
pub fn compile_iron_valley() -> Result<CompiledWorld, String> {
    compile_iron_valley_from(None)
}

/// Compile **Iron Valley** while preferring authored props under `<pack_dir>/props/` when given.
pub fn compile_iron_valley_from(pack_dir: Option<&Path>) -> Result<CompiledWorld, String> {
    let t = iron_valley_terrain();
    let mut layout = Layout::default();
    build_map_source(t, &mut layout);
    let scattered = scatter::scatter(t, &layout.keep_out);
    let mut instances = build_instances(t, &scattered);
    instances.extend(dressing::stock_dressing(t, &layout.keep_out));
    tracing::info!(
        plots = t.plots.len(),
        scattered = scattered.len(),
        instances = instances.len(),
        bridges = t.bridges.len(),
        min_road_normal_z = t.min_road_normal_z(),
        "iron_valley layout"
    );

    let prop_glbs = props::load_prop_glbs(pack_dir)?;
    let mut model_sources: BTreeMap<String, Vec<u8>> = prop_glbs.iter().cloned().collect();
    model_sources.extend(stock::collision_sources()?);

    let layer_names: Vec<String> = textures::LAYERS
        .iter()
        .map(|(name, _)| (*name).to_owned())
        .collect();
    let mut tiles = Vec::with_capacity(16);
    let mut splats = Vec::with_capacity(16);
    let per = IRON_VALLEY_TILE_RES as usize - 1;
    let span = IRON_VALLEY_MAX_Z - IRON_VALLEY_MIN_Z;
    for ty in 0..IRON_VALLEY_TILES_PER_AXIS {
        for tx in 0..IRON_VALLEY_TILES_PER_AXIS {
            let idx = ty * IRON_VALLEY_TILES_PER_AXIS + tx;
            let origin = Vec2::new(
                -IRON_VALLEY_HALF_EXTENT + tx as f32 * IRON_VALLEY_TILE_SIZE,
                -IRON_VALLEY_HALF_EXTENT + ty as f32 * IRON_VALLEY_TILE_SIZE,
            );
            let res = IRON_VALLEY_TILE_RES as usize;
            let mut samples = Vec::with_capacity(res * res);
            for j in 0..res {
                for i in 0..res {
                    let z = t.height.at(tx * per + i, ty * per + j);
                    let norm = ((z - IRON_VALLEY_MIN_Z) / span).clamp(0.0, 1.0);
                    samples.push((norm * f32::from(u16::MAX)).round() as u16);
                }
            }
            let splat_path = format!("maps/{IRON_VALLEY_MAP_NAME}/splat_{idx}.tga");
            splats.push((
                splat_path.clone(),
                textures::build_splat(t, origin, IRON_VALLEY_TILE_SIZE),
            ));
            tiles.push(HeightfieldTileInput {
                origin_xy: origin.to_array(),
                tile_size: IRON_VALLEY_TILE_SIZE,
                min_z: IRON_VALLEY_MIN_Z,
                max_z: IRON_VALLEY_MAX_Z,
                resolution: IRON_VALLEY_TILE_RES,
                samples,
                surface_flags: SURF_GRAVEL | SURF_GRASS,
                splat_path: Some(splat_path),
                material_layers: layer_names.clone(),
            });
        }
    }
    debug_assert_eq!(GRID_N, IRON_VALLEY_TILES_PER_AXIS * per + 1);

    let materials = textures::LAYERS
        .iter()
        .map(|(name, tex)| EgwMaterialRef {
            name: (*name).to_owned(),
            ktx2_path: None,
            fallback_path: tex.shader.to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: 0,
        })
        .collect();

    let input = WorldCompileInput {
        name: IRON_VALLEY_MAP_NAME.to_owned(),
        trenchbroom_map: Some(layout.map_source),
        heightfields: tiles,
        instances,
        sun: EgwSunLight {
            direction: [0.55, -0.48, -0.68],
            color: [1.0, 0.96, 0.88],
            intensity: 4.3,
            ambient: [0.46, 0.49, 0.54],
        },
        command_map: Some(EgwCommandMap {
            image_path: COMMAND_MAP_PATH.to_owned(),
            world_mins_xy: [-IRON_VALLEY_HALF_EXTENT, -IRON_VALLEY_HALF_EXTENT],
            world_maxs_xy: [IRON_VALLEY_HALF_EXTENT, IRON_VALLEY_HALF_EXTENT],
        }),
        materials,
        grass_mask_path: Some(GRASS_MAP_PATH.to_owned()),
        grass_layers: iron_valley_grass_layers(pack_dir)?,
        generate_preview_glb: false,
        model_sources,
        model_search_dirs: Vec::new(),
    };

    let mut compiled = compile_world(&input)?;
    compiled.extra_files.push((
        "scripts/iron_valley.arena".to_owned(),
        IRON_VALLEY_ARENA_SCRIPT.as_bytes().to_vec(),
    ));
    compiled.extra_files.push((
        SPEAKER_SCRIPT_PATH.to_owned(),
        build_speaker_script(t, &scattered).into_bytes(),
    ));
    for bundle in build_all_vehicle_glbs()? {
        compiled
            .extra_files
            .push((bundle.lod0_path, bundle.lod0_bytes));
        compiled
            .extra_files
            .push((bundle.lod1_path, bundle.lod1_bytes));
    }
    compiled.extra_files.extend(prop_glbs);
    compiled.extra_files.extend(splats);
    compiled
        .extra_files
        .push((GRASS_MAP_PATH.to_owned(), textures::build_grass_map(t)));
    compiled.extra_files.push((
        COMMAND_MAP_PATH.to_owned(),
        textures::build_command_map(t, &scattered),
    ));
    Ok(compiled)
}

const IRON_VALLEY_GRASS_TOML: &str = include_str!("../../../maps/iron_valley/grass.toml");

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GrassFile {
    world: GrassFileWorld,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GrassFileWorld {
    #[serde(default)]
    grass: Vec<crate::manifest::WorldGrassSpec>,
}

fn iron_valley_grass_layers(pack_dir: Option<&Path>) -> Result<Vec<EgwGrassLayer>, String> {
    let override_path = pack_dir
        .map(|dir| dir.join("grass.toml"))
        .filter(|p| p.is_file());
    let (origin, text) = match &override_path {
        Some(path) => (
            path.display().to_string(),
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?,
        ),
        None => (
            "maps/iron_valley/grass.toml".to_owned(),
            IRON_VALLEY_GRASS_TOML.to_owned(),
        ),
    };
    let file: GrassFile = toml::from_str(&text).map_err(|e| format!("{origin}: {e}"))?;
    let known: Vec<&str> = textures::LAYERS.iter().map(|(name, _)| *name).collect();
    file.world
        .grass
        .iter()
        .enumerate()
        .map(|(i, spec)| {
            let layer = spec.to_egw_layer();
            layer
                .validate(i)
                .map_err(|e| format!("{origin} [[world.grass]] #{}: {e}", i + 1))?;
            if let Some(unknown) = layer
                .material_weights
                .keys()
                .find(|name| !known.contains(&name.as_str()))
            {
                return Err(format!(
                    "{origin} [[world.grass]] #{} ({}): unknown terrain material '{unknown}' \
                     (known: {})",
                    i + 1,
                    layer.name,
                    known.join(", ")
                ));
            }
            Ok(layer)
        })
        .collect()
}

/// Build the `iron_valley.pk3` showcase archive in `out_dir` and return the written path.
///
/// # Errors
/// Returns [`ModkitError`] if compilation or ZIP packaging fails.
pub fn build_iron_valley_showcase_pk3(out_dir: &Path) -> Result<PathBuf, ModkitError> {
    let compiled = compile_iron_valley().map_err(ModkitError::Content)?;
    let out_pk3 = out_dir.join(format!("{IRON_VALLEY_MAP_NAME}.pk3"));
    let report = write_compiled_world_pk3(&compiled, &out_pk3)?;
    Ok(report.pk3)
}

fn prop_lods(kind: PropKind, near: f32) -> Vec<EgwLodEntry> {
    match kind.lod1_path() {
        Some(lod1) => vec![
            EgwLodEntry {
                max_distance: near,
                model_path: kind.path(),
            },
            EgwLodEntry {
                max_distance: 40_000.0,
                model_path: lod1,
            },
        ],
        None => Vec::new(),
    }
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

fn build_instances(t: &Terrain, scattered: &[Scattered]) -> Vec<EgwInstance> {
    let mut out = Vec::with_capacity(t.plots.len() + scattered.len());
    for plot in t.plots.iter().filter(|p| p.kind.stock_model().is_none()) {
        let occluder = plot.kind.is_building();
        out.push(EgwInstance {
            model_path: plot.kind.path(),
            origin: [round1(plot.center.x), round1(plot.center.y), round1(plot.z)],
            angles_deg: [0.0, round1(plot.yaw_deg), 0.0],
            scale: 1.0,
            hlod_cluster: Some(plot.cluster),
            gameplay_occluder: occluder,
            portal_area: -1,
            lod_models: prop_lods(plot.kind, 4_000.0),
        });
    }
    for s in scattered {
        let rock = matches!(
            s.kind,
            PropKind::RockBoulder | PropKind::RockSlab | PropKind::RockMossy
        );
        let tree = matches!(
            s.kind,
            PropKind::TreeTall
                | PropKind::TreeWide
                | PropKind::TreeRound
                | PropKind::TreeLarge
                | PropKind::TreeSlim
        );
        let near_lod_dist = if tree { 4_500.0 } else { 2_500.0 };
        out.push(EgwInstance {
            model_path: s.kind.path(),
            origin: [round1(s.pos.x), round1(s.pos.y), round1(s.pos.z)],
            angles_deg: s.angles,
            scale: s.scale,
            hlod_cluster: None,
            gameplay_occluder: rock && s.scale >= 1.35,
            portal_area: -1,
            lod_models: prop_lods(s.kind, near_lod_dist),
        });
    }
    out
}
