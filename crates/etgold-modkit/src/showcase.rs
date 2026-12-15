//! Procedural 128-player showcase ETGold World (`.egw`) generator: **Iron Valley**.
//!
//! Produces a 100% original, deterministic `49,152 × 49,152` Quake-unit battlefield (`±24,576`,
//! `4 × 4` tiled `12,288 × 12,288` `EHF1` heightfields at `193 × 193`, 64-unit spacing).
//! ETGold clients always mount `pak0.pk3`: stock assets are referenced by VFS path only, never
//! copied into the pack, and the build never reads them (see `showcase/stock.rs`).

mod audio_script;
mod compounds;
mod dressing;
mod fieldcraft;
mod map_brushes;
mod objectives;
mod props;
mod river;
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
use self::map_brushes::{
    BRIDGE_DECK, BRIDGE_STONE, FIELD_WALL, fmt_axis, fmt_f, push_ground_wall, push_obb_brush,
};
use self::props::PropKind;
use self::scatter::Scattered;
use self::spawns::{
    CAPTURE_SITES, Layout, TERRITORIES, build_map_source, origin_str, push_entity, territory_bounds,
};
use self::terrain::{GRID_N, Terrain};
use crate::ModkitError;
use crate::vehicles::build_all_vehicle_glbs;
use crate::world::{
    CompiledWorld, HeightfieldTileInput, WorldCompileInput, compile_world, write_compiled_world_pk3,
};

/// Map stem for the 128-player showcase world.
pub const IRON_VALLEY_MAP_NAME: &str = "ironvalley";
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

const LEVELSHOT_PATH: &str = "levelshots/ironvalley.png";
const COMMAND_MAP_PATH: &str = "levelshots/ironvalley_cc.tga";
const GRASS_MAP_PATH: &str = "maps/ironvalley/grass_map.tga";

const IRON_VALLEY_ARENA_SCRIPT: &str = "{\n\
    map             \"ironvalley\"\n\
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

/// Returns `true` when world `(x, y, z)` lies on a graded Iron Valley carriageway or road bridge
/// deck (excluding towpaths and riverbeds underneath bridges), used during offline navmesh baking
/// so `NAV_AREA_ROAD_VEHICLE` marks actual roads and vehicle bridges rather than off-road fields.
#[must_use]
pub(crate) fn is_iron_valley_road_or_bridge(x: f32, y: f32, z: f32) -> bool {
    let t = iron_valley_terrain();
    let p = Vec2::new(x, y);
    for b in &t.bridges {
        let span = b.b - b.a;
        let len = span.length();
        if len < 1.0 {
            continue;
        }
        let dir = span / len;
        let rel = p - b.a;
        let along = rel.dot(dir);
        let lat = dir.perp_dot(rel).abs();
        if along >= -64.0
            && along <= len + 64.0
            && lat <= b.half_width + 32.0
            && (z - b.deck_top).abs() <= 48.0
        {
            return true;
        }
    }
    t.road_core.sample(x, y) >= 0.25 && (z - t.height.sample(x, y)).abs() <= 48.0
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
    instances.extend(dressing::stock_dressing(
        t,
        &layout.keep_out,
        &layout.gameplay,
    ));
    instances.extend(river::bridge_cover_instances(t));
    tracing::info!(
        plots = t.plots.len(),
        scattered = scattered.len(),
        instances = instances.len(),
        bridges = t.bridges.len(),
        min_road_normal_z = t.min_road_normal_z(),
        "ironvalley layout"
    );

    let prop_glbs = props::load_prop_glbs(pack_dir)?;
    let mut model_sources: BTreeMap<String, Vec<u8>> = prop_glbs.iter().cloned().collect();
    model_sources.extend(stock::collision_sources()?);
    // Capture-site compound cover pieces + furnished interiors (generated `cmp_*` models).
    let compound_glbs = compounds::generated_glbs()?;
    model_sources.extend(compound_glbs.iter().cloned());
    // Authored interior dressing: whichever decor `.glb`s exist are packed and placed.
    let (decor_glbs, decor) = compounds::load_decor_glbs(pack_dir);
    model_sources.extend(decor_glbs.iter().cloned());
    instances.extend(compounds::compound_instances(t, &prop_glbs, &decor));
    clear_clutter_around_mg42s(&mut instances, &layout.gameplay);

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

    // Terrain layers are stock temperate textures, referenced by name (resolved from pak0).
    // Every one is 512², so a 256-unit repeat gives stock ET's 2 texels per unit at eye level
    // (the renderer default of ~384 units reads blurry). Gravel (roads, yards) is walked on most
    // and gets a little more density. Denser repeats (~160-192) shrink the stock pebbles and
    // cracks below their original ET scale and make mid-distance ground look like noise.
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
            uv_world_size: Some(if *name == "ironvalley/gravel" {
                224.0
            } else {
                256.0
            }),
        })
        .collect();

    let input = WorldCompileInput {
        name: IRON_VALLEY_MAP_NAME.to_owned(),
        trenchbroom_map: Some(layout.map_source),
        heightfields: tiles,
        instances,
        // Side-lit afternoon sun strictly perpendicular to the East-West Axis <-> Allies battle
        // axis (sun due South at 50° elevation: `toward_sun_et = [0.0, -0.643, 0.766]`, light
        // travelling North and down `[0.0, 0.643, -0.766]`): neither Axis pushing East (+X) nor
        // Allies pushing West (-X) face into the sun, and the higher elevation lifts the solar
        // glare disc above combat sightlines (including south-facing flanks and Radar Hill) while
        // keeping crisp cross-valley relief shadows.
        sun: EgwSunLight {
            direction: [0.0, 0.643, -0.766],
            color: [1.0, 0.94, 0.86],
            intensity: 2.5,
            ambient: [0.28, 0.34, 0.44],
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
    let scenario = match pack_dir
        .map(|dir| dir.join("scenario.toml"))
        .filter(|p| p.is_file())
    {
        Some(path) => String::from_utf8(
            crate::terrain_import::read_bounded_file(&path, etgold_bsp::scenario::MAX_BYTES as u64)
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?,
        None => include_str!("../../../maps/ironvalley/scenario.toml").to_owned(),
    };
    etgold_bsp::scenario::Definition::parse(&scenario)?
        .check_bindings(&compiled.manifest.entity_string)?;
    compiled.manifest.scenario = Some(scenario);
    compiled.manifest.version = etgold_bsp::scenario::FORMAT;
    // Play-area bounds (`egw_bounds_*` worldspawn keys, mode `both`): a 10 s
    // return-to-battlefield timer outside the playable rectangle inside the mountain rim, and
    // hard clip walls 1,024u further out, so nobody walks the rim crest to the world edge.
    let (play_lo, play_hi) = objectives::play_area();
    let wall_lim = Vec2::splat(IRON_VALLEY_HALF_EXTENT - 256.0);
    let mut resolved = crate::bounds::apply_world_bounds(
        &mut compiled.manifest,
        &crate::manifest::WorldBoundsConfig {
            mode: crate::manifest::WorldBoundsMode::ClipWall,
            inset: 0.0,
            return_timeout_secs: 10.0,
            mins_xy: Some((play_lo - 1_024.0).max(-wall_lim).to_array()),
            maxs_xy: Some((play_hi + 1_024.0).min(wall_lim).to_array()),
            wall_height_min: None,
            wall_height_max: None,
        },
    )?;
    resolved.mode = crate::manifest::WorldBoundsMode::Both;
    resolved.playable_mins_xy = play_lo.to_array();
    resolved.playable_maxs_xy = play_hi.to_array();
    compiled.manifest.entity_string =
        crate::bounds::inject_worldspawn_bounds_keys(&compiled.manifest.entity_string, &resolved);
    compiled
        .refresh_manifest_toml()
        .map_err(|e| format!("re-serialize Iron Valley manifest: {e}"))?;
    compiled.extra_files.push((
        "scripts/ironvalley.arena".to_owned(),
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
    // Pack-shipped custom vehicles (`vehicles/light_car.vehicle.toml` + its `.glb` LODs).
    compiled
        .extra_files
        .extend(crate::vehicles::iron_valley_vehicle_files(pack_dir)?);
    compiled.extra_files.extend(prop_glbs);
    compiled.extra_files.extend(compound_glbs);
    compiled.extra_files.extend(decor_glbs);
    compiled
        .extra_files
        .extend(river::bridge_objective_glbs(t)?);
    compiled.extra_files.extend(splats);
    compiled
        .extra_files
        .push((GRASS_MAP_PATH.to_owned(), textures::build_grass_map(t)));
    compiled.extra_files.push((
        LEVELSHOT_PATH.to_owned(),
        include_bytes!("../../../maps/ironvalley/src/levelshots/ironvalley.png").to_vec(),
    ));
    compiled.extra_files.push((
        COMMAND_MAP_PATH.to_owned(),
        textures::build_command_map(t, &scattered),
    ));
    Ok(compiled)
}

/// Drop loose clutter (crates, drums, barrels, cargo, generated compound pieces) that the
/// independent dressing passes dropped onto an MG42 emplacement: the gun and its gunner need a
/// clear tripod footprint, and a muzzle buried in a crate's hull would stop every round.
fn clear_clutter_around_mg42s(instances: &mut Vec<EgwInstance>, plan: &objectives::GameplayPlan) {
    const CLEAR_RADIUS: f32 = 64.0;
    const CLUTTER: [&str; 8] = [
        "supply_crate",
        "fuel_drum",
        "barrel_a",
        "tarp_cargo_stack",
        "timber_log_pile",
        "spool",
        "haystack",
        "/cmp_",
    ];
    let before = instances.len();
    instances.retain(|inst| {
        let path = inst.model_path.as_str();
        if !CLUTTER.iter().any(|c| path.contains(c)) {
            return true;
        }
        let p = Vec2::new(inst.origin[0], inst.origin[1]);
        !plan
            .mg42s
            .iter()
            .any(|m| (m.pos - p).length() < CLEAR_RADIUS)
    });
    let removed = before - instances.len();
    if removed > 0 {
        tracing::debug!(
            removed,
            "ironvalley: cleared clutter from MG42 emplacements"
        );
    }
}

const IRON_VALLEY_GRASS_TOML: &str = include_str!("../../../maps/ironvalley/grass.toml");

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
            "maps/ironvalley/grass.toml".to_owned(),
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

/// Build the `ironvalley.pk3` showcase archive in `out_dir` and return the written path.
///
/// # Errors
/// Returns [`ModkitError`] if compilation or ZIP packaging fails.
pub fn build_iron_valley_showcase_pk3(out_dir: &Path) -> Result<PathBuf, ModkitError> {
    let mut compiled = compile_iron_valley().map_err(ModkitError::Content)?;
    compiled.bake_navmesh().map_err(ModkitError::Content)?;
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
    // The Radar Hill dish is drawn by its `egw_objective` (intact / destroyed models).
    for plot in t
        .plots
        .iter()
        .filter(|p| p.kind.stock_model().is_none() && p.kind != PropKind::RadarDishLarge)
    {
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
            // Hedgerows are opaque sight blockers.
            gameplay_occluder: (rock && s.scale >= 1.35)
                || matches!(s.kind, PropKind::Hedgerow | PropKind::HedgerowGap),
            portal_area: -1,
            lod_models: prop_lods(s.kind, near_lod_dist),
        });
    }
    out
}
