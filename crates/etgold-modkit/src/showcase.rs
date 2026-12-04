//! Procedural 128-player showcase ETGold World (`.egw`) generator: **Iron Valley** (#56, #85).
//!
//! Produces a 100% original, deterministic `49,152 × 49,152` Quake-unit battlefield (`±24,576`,
//! `4 × 4` tiled `12,288 × 12,288` `EHF1` heightfields at `193 × 193`, 64-unit spacing):
//! - Organic terrain: domain-warped fBm rolling hills, ridged-multifractal crests, designed hills
//!   and ridges, perimeter mountains, and a meandering river channel down the middle.
//! - Flattened Axis (west) and Allies (east) HQ plateaus, villages, a farm on each flank, a river
//!   town, a radar hilltop and a rail depot, linked by graded vehicle roads (`<= 15%` grade)
//!   with three concrete bridges.
//! - 9 strategic territories (2 HQs + 7 contested sectors) in a 16-edge tactical graph, capture
//!   points, 64 spawns per team at each HQ plus neutral forward spawn clusters in every sector.
//! - 6 tank and 6 transport-truck `vehicle_spawn` pads.
//! - Procedural `.glb` props dressed in stock W:ET textures (#138): 5 leaf-card trees, 2 bushes,
//!   3 rocks (each with an LOD1), enterable houses / cottages / farmhouses / barns / warehouses /
//!   churches with doorways, windows, floors, stairs and pitched roofs, bunkers, watchtowers.
//!   Solid parts carry `col_*` collision nodes compiled to brushes (#84).
//! - Stock `.md3` / `.mdc` set dressing (sandbags, dragon's teeth, supply stands, wire, PaK 75,
//!   radar, debris, barrels, spools, lorry wrecks) with compile-time hull collision.
//! - Stock temperate terrain layers blended by original per-tile RGBA splat maps, textured world
//!   brushes (`.egwsurf`), the `sd_batterysky` sky and a hill-shaded command map.
//!
//! ETGold clients always mount `pak0.pk3`: stock assets are referenced by VFS path only, never
//! copied into the pack, and the build never reads them (see `showcase/stock.rs`).

mod dressing;
mod props;
mod scatter;
mod stock;
mod terrain;
mod textures;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use etgold_bsp::{
    EgwCommandMap, EgwGrassLayer, EgwInstance, EgwLodEntry, EgwMaterialRef, EgwSunLight,
};
use etgold_physics::{SURF_GRASS, SURF_GRAVEL};
use glam::{Vec2, Vec3};

use self::props::PropKind;
use self::scatter::Scattered;
use self::terrain::{
    FLOODPLAIN_Z, GRID_N, HQ_X, Obb, RIVER_BED_Z, RIVER_CLEARANCE, RIVER_END_Y, RIVER_WATER_END_Y,
    RIVER_WATER_Z, Terrain, river_carve_weight, river_x, site,
};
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
const SPEAKER_SCRIPT_PATH: &str = "sound/maps/iron_valley.sps";
/// Stock surfaces of the world brushes `(top / bottom, sides)` (#138).
const BRIDGE_DECK: (&str, &str) = (
    "textures/assault_rock/concrete_m02",
    "textures/castle_wall/castle_c17",
);
const BRIDGE_STONE: (&str, &str) = (
    "textures/castle_wall/castle_c17",
    "textures/castle_wall/castle_c17",
);
const FIELD_WALL: (&str, &str) = (
    "textures/town_wall/town_c38a",
    "textures/town_wall/town_c38a",
);
const REVETMENT: (&str, &str) = (
    "textures/miltary_wall/concrete_m01",
    "textures/miltary_wall/concrete_m01",
);
const PLATFORM: (&str, &str) = (
    "textures/miltary_wall/concrete_c05",
    "textures/miltary_wall/concrete_c05",
);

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

/// Deterministic Z-up ground height of **Iron Valley** at world `(x, y)` (bilinear over the
/// quantised heightfield samples shared by all `16` tiles).
#[must_use]
pub fn iron_valley_height(x: f32, y: f32) -> f32 {
    iron_valley_terrain().height.sample(x, y)
}

/// Compile the original 128-player **Iron Valley** showcase world (`.egw`) and all bundled
/// heightfields, splat maps, textures, command map, authored `.glb` props, vehicle models, and
/// `.arena` metadata.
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
    // Authored site dressing (rail depot, cargo, palisades, signposts, farm fences) + stock pak0
    // set dressing (sandbag walls, supply stands, wire, debris, wrecks, ...).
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
    // Authored props carry their own `col_*` nodes; stock models get compile-time-only hull
    // `.glb`s keyed by their pak0 path (never packaged).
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

    // Terrain layers are stock temperate textures, referenced by name (resolved from pak0).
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
        // Crisp European afternoon sun under `sd_batterysky`, lifted to match Iron Valley's
        // concept art daylight.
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

/// Iron Valley ground cover, authored as `[[world.grass]]` data (not code) in
/// `maps/iron_valley/grass.toml` so the showcase uses the same schema, conversion and validation
/// as community `pack.toml` worlds.
const IRON_VALLEY_GRASS_TOML: &str = include_str!("../../../maps/iron_valley/grass.toml");

/// `grass.toml` root: only the `[[world.grass]]` array of a `pack.toml`.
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

/// Parse Iron Valley's grass layers, preferring `<pack_dir>/grass.toml` over the embedded copy.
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

#[derive(Default)]
struct Layout {
    map_source: String,
    /// Scatter keep-out circles (spawns, vehicle pads, capture points, cover walls).
    keep_out: Vec<(Vec2, f32)>,
}

/// Territory region: `(id, display name, mins_xy, maxs_xy, hq team)`.
type TerritoryDef = (
    &'static str,
    &'static str,
    [f32; 2],
    [f32; 2],
    Option<&'static str>,
);

const TERRITORIES: [TerritoryDef; 9] = [
    (
        "axis_hq",
        "Axis Headquarters",
        [-24_576.0, -6_000.0],
        [-15_500.0, 6_000.0],
        Some("axis"),
    ),
    (
        "westbrook",
        "Westbrook Village",
        [-15_500.0, 4_200.0],
        [-5_200.0, 15_000.0],
        None,
    ),
    (
        "kesselfeld",
        "Kesselfeld Farm",
        [-15_500.0, -15_000.0],
        [-5_800.0, -4_200.0],
        None,
    ),
    (
        "radar_hill",
        "Radar Hill",
        [-3_500.0, 10_500.0],
        [7_500.0, 22_000.0],
        None,
    ),
    (
        "millford",
        "Millford Crossing",
        [-5_200.0, -4_200.0],
        [5_200.0, 4_200.0],
        None,
    ),
    (
        "rail_depot",
        "Rail Depot",
        [-7_500.0, -22_000.0],
        [3_500.0, -10_500.0],
        None,
    ),
    (
        "hollow_farm",
        "Hollow Farm",
        [5_200.0, 4_200.0],
        [15_500.0, 15_000.0],
        None,
    ),
    (
        "eastvale",
        "Eastvale Village",
        [5_200.0, -15_000.0],
        [15_500.0, -4_200.0],
        None,
    ),
    (
        "allies_hq",
        "Allied Headquarters",
        [15_500.0, -6_000.0],
        [24_576.0, 6_000.0],
        Some("allies"),
    ),
];

const TERRITORY_LINKS: [(&str, &str); 16] = [
    ("axis_hq", "westbrook"),
    ("axis_hq", "kesselfeld"),
    ("axis_hq", "millford"),
    ("westbrook", "radar_hill"),
    ("westbrook", "millford"),
    ("kesselfeld", "rail_depot"),
    ("kesselfeld", "millford"),
    ("radar_hill", "millford"),
    ("rail_depot", "millford"),
    ("radar_hill", "hollow_farm"),
    ("rail_depot", "eastvale"),
    ("millford", "hollow_farm"),
    ("millford", "eastvale"),
    ("hollow_farm", "allies_hq"),
    ("eastvale", "allies_hq"),
    ("millford", "allies_hq"),
];

/// Contested capture site: `(territory, site, road, point name, capture radius)`.
type CaptureSite = (&'static str, &'static str, &'static str, &'static str, f32);

const CAPTURE_SITES: [CaptureSite; 8] = [
    ("westbrook", "westbrook", "north_road", "A", 440.0),
    ("kesselfeld", "kesselfeld", "south_road", "A", 420.0),
    ("radar_hill", "radar_hill", "radar_track", "A", 460.0),
    ("millford", "millford_w", "highway", "A", 420.0),
    ("millford", "millford_e", "highway", "B", 420.0),
    ("rail_depot", "rail_depot", "depot_track", "A", 480.0),
    ("hollow_farm", "hollow_farm", "north_road", "A", 420.0),
    ("eastvale", "eastvale", "south_road", "A", 440.0),
];

fn fmt_f(v: f32) -> String {
    let r = (v * 100.0).round() / 100.0;
    if r == 0.0 {
        "0".to_owned()
    } else {
        format!("{r}")
    }
}

/// Oriented box brush (yaw about +Z) in TrenchBroom Valve 220 format: three points per face,
/// clockwise seen from outside, so `(p2 - p0) x (p1 - p0)` is the outward normal. Texture axes
/// follow the box (sides: `u` along the face, `v` down; caps: along the box axes) at ET's `0.5`
/// texel scale, so rotated walls never stretch their stock textures.
fn push_obb_brush(out: &mut String, center: Vec3, half: Vec3, yaw: f32, shaders: (&str, &str)) {
    let u = Vec3::new(yaw.cos(), yaw.sin(), 0.0);
    let v = Vec3::new(-yaw.sin(), yaw.cos(), 0.0);
    let z = Vec3::Z;
    // (outward normal axis, offset, t1, t2) with t1 x t2 = normal.
    let faces = [
        (u * half.x, v, z),
        (-u * half.x, z, v),
        (v * half.y, z, u),
        (-v * half.y, u, z),
        (z * half.z, u, v),
        (-z * half.z, v, u),
    ];
    out.push_str("{\n");
    for (offset, t1, t2) in faces {
        let p0 = center + offset;
        let p1 = p0 + t2 * 64.0;
        let p2 = p0 + t1 * 64.0;
        let n = offset.normalize_or_zero();
        let (shader, tu, tv) = if n.z.abs() > 0.5 {
            (shaders.0, u, -v)
        } else {
            (shaders.1, z.cross(n), -z)
        };
        let _ = writeln!(
            out,
            "( {} {} {} ) ( {} {} {} ) ( {} {} {} ) {shader} [ {} {} {} 0 ] [ {} {} {} 0 ] 0 0.5 0.5",
            fmt_f(p0.x),
            fmt_f(p0.y),
            fmt_f(p0.z),
            fmt_f(p1.x),
            fmt_f(p1.y),
            fmt_f(p1.z),
            fmt_f(p2.x),
            fmt_f(p2.y),
            fmt_f(p2.z),
            fmt_axis(tu.x),
            fmt_axis(tu.y),
            fmt_axis(tu.z),
            fmt_axis(tv.x),
            fmt_axis(tv.y),
            fmt_axis(tv.z),
        );
    }
    out.push_str("}\n");
}

/// Texture-axis component with four decimals.
fn fmt_axis(v: f32) -> String {
    let r = (v * 10_000.0).round() / 10_000.0;
    if r == 0.0 {
        "0".to_owned()
    } else {
        format!("{r}")
    }
}

/// Wall brush standing on the terrain: bottom sunk below the lowest sample, top `height` above
/// the mean ground.
fn push_ground_wall(t: &Terrain, out: &mut String, obb: &Obb, height: f32, shaders: (&str, &str)) {
    let samples = obb.samples();
    let lo = samples
        .iter()
        .map(|p| t.height.sample(p.x, p.y))
        .fold(f32::INFINITY, f32::min);
    let mean = samples
        .iter()
        .map(|p| t.height.sample(p.x, p.y))
        .sum::<f32>()
        / samples.len() as f32;
    let z0 = lo - 32.0;
    let z1 = mean + height;
    let yaw = obb.u.y.atan2(obb.u.x);
    push_obb_brush(
        out,
        obb.c.extend((z0 + z1) * 0.5),
        Vec3::new(obb.half.x, obb.half.y, (z1 - z0) * 0.5),
        yaw,
        shaders,
    );
}

fn push_entity(out: &mut String, props: &[(&str, String)]) {
    out.push_str("{\n");
    for (k, v) in props {
        let _ = writeln!(out, "\"{k}\" \"{v}\"");
    }
    out.push_str("}\n");
}

fn origin_str(p: Vec3) -> String {
    format!("{} {} {}", p.x.round(), p.y.round(), p.z.round())
}

fn push_spawn(out: &mut String, classname: &str, p: Vec2, z_off: f32, angle: f32) {
    let z = iron_valley_terrain().height.sample(p.x, p.y) + z_off;
    push_entity(
        out,
        &[
            ("classname", classname.to_owned()),
            ("origin", origin_str(p.extend(z))),
            ("angle", format!("{}", angle.round())),
        ],
    );
}

/// Emit a single convex trapezoidal `CONTENTS_WATER` river segment spanning `y0..y1`, with
/// `stock::WATER_SHADER` on the top horizontal water surface and `common/nodraw` on all other
/// faces so consecutive segments meet seamlessly along `y = y_i` with zero Z-fighting.
fn push_river_water_brushes(out: &mut String) {
    const SEGMENTS: usize = 48;
    // Wide enough to reach cleanly underneath every gentle beach shoreline (`d <= ~560u`) while
    // staying buried well below the surrounding floodplain (`FLOODPLAIN_Z = 196`).
    const HALF_W: f32 = 740.0;
    let z_top = RIVER_WATER_Z;
    let z_bot = RIVER_BED_Z - 64.0;
    let y_min = -RIVER_WATER_END_Y;
    let dy = (2.0 * RIVER_WATER_END_Y) / SEGMENTS as f32;
    let nodraw = "common/nodraw";
    let water = stock::WATER_SHADER;
    let plane_line = |out: &mut String,
                      p0: Vec3,
                      p1: Vec3,
                      p2: Vec3,
                      shader: &str,
                      u: Vec3,
                      v: Vec3,
                      scale: f32| {
        let _ = writeln!(
            out,
            "( {} {} {} ) ( {} {} {} ) ( {} {} {} ) {shader} [ {} {} {} 0 ] [ {} {} {} 0 ] 0 {scale} {scale}",
            fmt_f(p0.x),
            fmt_f(p0.y),
            fmt_f(p0.z),
            fmt_f(p1.x),
            fmt_f(p1.y),
            fmt_f(p1.z),
            fmt_f(p2.x),
            fmt_f(p2.y),
            fmt_f(p2.z),
            fmt_axis(u.x),
            fmt_axis(u.y),
            fmt_axis(u.z),
            fmt_axis(v.x),
            fmt_axis(v.y),
            fmt_axis(v.z),
        );
    };
    for i in 0..SEGMENTS {
        let y0 = y_min + i as f32 * dy;
        let y1 = y0 + dy;
        let x0 = river_x(y0);
        let x1 = river_x(y1);
        out.push_str("{\n");
        // Top (+Z): water surface with world-aligned UVs.
        plane_line(
            out,
            Vec3::new(x0, y0, z_top),
            Vec3::new(x0, y1, z_top),
            Vec3::new(x0 + 64.0, y0, z_top),
            water,
            Vec3::X,
            Vec3::NEG_Y,
            1.0,
        );
        // Bottom (-Z)
        plane_line(
            out,
            Vec3::new(x0, y0, z_bot),
            Vec3::new(x0 + 64.0, y0, z_bot),
            Vec3::new(x0, y1, z_bot),
            nodraw,
            Vec3::X,
            Vec3::NEG_Y,
            1.0,
        );
        // North (+Y)
        plane_line(
            out,
            Vec3::new(x1, y1, z_bot),
            Vec3::new(x1 + 64.0, y1, z_bot),
            Vec3::new(x1, y1, z_top),
            nodraw,
            Vec3::X,
            Vec3::NEG_Z,
            1.0,
        );
        // South (-Y)
        plane_line(
            out,
            Vec3::new(x0, y0, z_bot),
            Vec3::new(x0, y0, z_top),
            Vec3::new(x0 + 64.0, y0, z_bot),
            nodraw,
            Vec3::X,
            Vec3::NEG_Z,
            1.0,
        );
        // East (+X outward)
        let ea = Vec3::new(x0 + HALF_W, y0, z_bot);
        let eb = Vec3::new(x1 + HALF_W, y1, z_bot);
        plane_line(
            out,
            ea,
            ea + Vec3::Z * 64.0,
            eb,
            nodraw,
            Vec3::Y,
            Vec3::NEG_Z,
            1.0,
        );
        // West (-X outward)
        let wa = Vec3::new(x0 - HALF_W, y0, z_bot);
        let wb = Vec3::new(x1 - HALF_W, y1, z_bot);
        plane_line(
            out,
            wa,
            wb,
            wa + Vec3::Z * 64.0,
            nodraw,
            Vec3::Y,
            Vec3::NEG_Z,
            1.0,
        );
        out.push_str("}\n");
    }
}

/// Emit solid fortifications and invisible `common/clip` barriers sealing both north and south
/// ends of the valley river (`y = ±RIVER_END_Y`) so players cannot swim off the map or see into
/// the border void:
/// - Bank-to-bank invisible `common/clip` wall along the waterline barbed wire boom.
/// - Concrete river-boom bank abutments and in-water pylons anchoring the wire fence.
/// - Stepped stone dam / spillway headwall with buttresses closing the river gorge behind it.
fn push_river_end_barriers(out: &mut String) {
    const CLIP: (&str, &str) = ("common/clip", "common/clip");
    for sign in [-1.0_f32, 1.0] {
        let y_bar = sign * RIVER_END_Y;
        let rx = river_x(y_bar);
        let dx_dy = (river_x(y_bar + 128.0) - river_x(y_bar - 128.0)) / 256.0;
        let out_dir = Vec2::new(sign * dx_dy, sign).normalize();
        let across = out_dir.perp();
        let base = Vec2::new(rx, y_bar);
        let yaw_across = across.y.atan2(across.x);

        // 1. Invisible solid clip barrier right along the barbed-wire line, embedded deeply into
        //    both flanking gorge cliffs and stretching well above the surface.
        let clip_bot = RIVER_BED_Z - 64.0;
        let clip_top = RIVER_WATER_Z + 1_280.0;
        push_obb_brush(
            out,
            (base + out_dir * 24.0).extend((clip_bot + clip_top) * 0.5),
            Vec3::new(1_500.0, 28.0, (clip_top - clip_bot) * 0.5),
            yaw_across,
            CLIP,
        );

        // 2. Heavy concrete bank abutments anchoring both sides of the river boom.
        let abut_bot = RIVER_BED_Z - 64.0;
        let abut_top = FLOODPLAIN_Z + 112.0;
        for side in [-1.0_f32, 1.0] {
            push_obb_brush(
                out,
                (base + across * (side * 470.0)).extend((abut_bot + abut_top) * 0.5),
                Vec3::new(92.0, 72.0, (abut_top - abut_bot) * 0.5),
                yaw_across,
                BRIDGE_STONE,
            );
        }

        // 3. In-water concrete boom pylons supporting the barbed wire across the channel.
        let pylon_bot = RIVER_BED_Z - 48.0;
        let pylon_top = RIVER_WATER_Z + 76.0;
        for side in [-1.0_f32, 1.0] {
            push_obb_brush(
                out,
                (base + across * (side * 165.0) + out_dir * 12.0)
                    .extend((pylon_bot + pylon_top) * 0.5),
                Vec3::new(24.0, 24.0, (pylon_top - pylon_bot) * 0.5),
                yaw_across,
                BRIDGE_STONE,
            );
        }

        // 4. Stepped stone Alpine dam / weir headwall with valley-facing buttresses tucked into
        //    the closing canyon walls behind the water volume termination.
        let dam_center = base + out_dir * 860.0;
        let dam_bot = RIVER_BED_Z - 64.0;
        let dam_top = RIVER_WATER_Z + 440.0;
        push_obb_brush(
            out,
            dam_center.extend((dam_bot + dam_top) * 0.5),
            Vec3::new(1_150.0, 96.0, (dam_top - dam_bot) * 0.5),
            yaw_across,
            BRIDGE_STONE,
        );
        let but_top = dam_top - 36.0;
        for &u in &[-340.0_f32, -110.0, 110.0, 340.0] {
            push_obb_brush(
                out,
                (dam_center + across * u - out_dir * 110.0).extend((dam_bot + but_top) * 0.5),
                Vec3::new(36.0, 56.0, (but_top - dam_bot) * 0.5),
                yaw_across,
                REVETMENT,
            );
        }
    }
}

/// Territory XY bounds `[lo, hi]` for `region_id`.
fn territory_bounds(region_id: &str) -> ([f32; 2], [f32; 2]) {
    TERRITORIES
        .iter()
        .find(|(id, ..)| *id == region_id)
        .map(|(_, _, lo, hi, _)| (*lo, *hi))
        .unwrap_or(([-IRON_VALLEY_HALF_EXTENT; 2], [IRON_VALLEY_HALF_EXTENT; 2]))
}

/// Place tactical off-road forward spawn clusters (`info_player_deathmatch`) around a contested
/// capture site, strictly inside the owning territory AABB, clear of roads, buildings, obstacles,
/// and the river, and facing toward the objective.
fn place_sector_spawns(
    t: &Terrain,
    out: &mut String,
    keep_out: &mut Vec<(Vec2, f32)>,
    region_id: &str,
    site_id: &str,
    road_name: &str,
) {
    let c = site(site_id).center;
    let (lo, hi) = territory_bounds(region_id);
    let in_region = |p: Vec2| {
        p.x > lo[0] + 120.0 && p.x < hi[0] - 120.0 && p.y > lo[1] + 120.0 && p.y < hi[1] - 120.0
    };
    let valid_spot = |p: Vec2, placed: &[Vec2], min_road_clear: f32| -> bool {
        if !in_region(p) {
            return false;
        }
        if t.road_clear.sample(p.x, p.y) < min_road_clear {
            return false;
        }
        if river_carve_weight(p.x, p.y) > 0.01 || (p.x - river_x(p.y)).abs() < RIVER_CLEARANCE {
            return false;
        }
        if t.height.sample(p.x, p.y) < RIVER_WATER_Z + 40.0 || t.height.normal(p.x, p.y).z < 0.88 {
            return false;
        }
        if t.plots.iter().any(|pl| pl.obb().contains(p, 56.0))
            || t.obstacles.iter().any(|o| o.contains(p, 56.0))
        {
            return false;
        }
        !placed.iter().any(|q| (*q - p).length() < 96.0)
    };

    let mut candidates: Vec<(Vec2, f32)> = Vec::new();
    match site_id {
        // Radar Hill: covered rear compound positions behind the two bunkers and rim sandbags.
        "radar_hill" => {
            for &(dx, dy) in &[
                (-380.0f32, 340.0),
                (-240.0, 380.0),
                (-100.0, 480.0),
                (120.0, 480.0),
                (260.0, 380.0),
                (400.0, 340.0),
                (-540.0, 60.0),
                (-540.0, -80.0),
                (540.0, 60.0),
                (540.0, -80.0),
                (-300.0, -520.0),
                (300.0, -520.0),
                (-480.0, 440.0),
                (480.0, 440.0),
                (-340.0, 560.0),
                (340.0, 560.0),
                (-160.0, -500.0),
                (160.0, -500.0),
                (-560.0, 360.0),
                (560.0, 360.0),
            ] {
                let p = c + Vec2::new(dx, dy);
                let face = (c - p).try_normalize().unwrap_or(Vec2::NEG_Y);
                candidates.push((p, face.y.atan2(face.x).to_degrees()));
            }
        }
        // Rail Depot: covered yard aprons in front of warehouses and behind the western perimeter.
        "rail_depot" => {
            for &(dx, dy) in &[
                (-480.0f32, -520.0),
                (-480.0, -380.0),
                (-480.0, -240.0),
                (-480.0, 260.0),
                (-480.0, 400.0),
                (-480.0, 540.0),
                (-140.0, 460.0),
                (40.0, 460.0),
                (200.0, 460.0),
                (-160.0, -680.0),
                (20.0, -680.0),
                (-340.0, -680.0),
                (-920.0, 240.0),
                (-920.0, -220.0),
                (-300.0, -820.0),
                (-120.0, -820.0),
                (60.0, -820.0),
                (-1_180.0, 360.0),
                (-1_180.0, -360.0),
                (-660.0, 880.0),
            ] {
                let p = c + Vec2::new(dx, dy);
                let face = (c - p).try_normalize().unwrap_or(Vec2::X);
                candidates.push((p, face.y.atan2(face.x).to_degrees()));
            }
        }
        // Villages, farms & Millford crossing: flanking off-road courtyards, alleys and backyards
        // on both sides of the road so players spawn in cover instead of in front of oncoming tanks.
        _ => {
            let road = t.road(road_name);
            let k0 = road.closest(c);
            let tangent = road.tangent(k0);
            let across = tangent.perp();
            let base = road.points[k0];
            for dist in [
                road.half_width + 140.0,
                road.half_width + 260.0,
                road.half_width + 420.0,
                road.half_width + 580.0,
                road.half_width + 740.0,
            ] {
                for side in [-1.0f32, 1.0] {
                    for along in [
                        -420.0f32, 420.0, -580.0, 580.0, -740.0, 740.0, -240.0, 240.0, -920.0,
                        920.0, -1_100.0, 1_100.0,
                    ] {
                        let p = base + tangent * along + across * (side * dist);
                        let to_obj = (c - p).try_normalize().unwrap_or(tangent);
                        candidates.push((p, to_obj.y.atan2(to_obj.x).to_degrees()));
                    }
                }
            }
        }
    }

    let mut placed: Vec<Vec2> = Vec::new();
    const TARGET_PER_SITE: usize = 12;
    for &(p, angle) in &candidates {
        if placed.len() >= TARGET_PER_SITE {
            break;
        }
        if valid_spot(p, &placed, 72.0) {
            push_spawn(out, "info_player_deathmatch", p, 32.0, angle);
            keep_out.push((p, 84.0));
            placed.push(p);
        }
    }
    // Relax road-verge margin slightly if tight village geometry left fewer than 8 spawns.
    if placed.len() < 8 {
        for &(p, angle) in &candidates {
            if placed.len() >= 8 {
                break;
            }
            if valid_spot(p, &placed, 16.0) {
                push_spawn(out, "info_player_deathmatch", p, 32.0, angle);
                keep_out.push((p, 84.0));
                placed.push(p);
            }
        }
    }
}

fn build_map_source(t: &Terrain, layout: &mut Layout) {
    let out = &mut layout.map_source;
    out.push_str("// Original ETGold Iron Valley 128p showcase geometry (#56, #85)\n{\n");
    out.push_str(
        "\"classname\" \"worldspawn\"\n\"message\" \"Iron Valley\"\n\"egw_no_fog\" \"1\"\n",
    );
    // Stock sky shader drawn by the client's Q3 sky renderer (#138).
    let _ = writeln!(out, "\"sky\" \"{}\"", stock::SKY_SHADER);

    // Bridges: deck, parapets and a centre pier over the river bed.
    for b in &t.bridges {
        let dir = (b.b - b.a).normalize_or_zero();
        let yaw = dir.y.atan2(dir.x);
        let len = (b.b - b.a).length();
        let mid = (b.a + b.b) * 0.5;
        let across = dir.perp();
        push_obb_brush(
            out,
            mid.extend(b.deck_top - 20.0),
            Vec3::new(len * 0.5, b.half_width, 20.0),
            yaw,
            BRIDGE_DECK,
        );
        for side in [-1.0f32, 1.0] {
            push_obb_brush(
                out,
                (mid + across * side * (b.half_width + 12.0)).extend(b.deck_top + 4.0),
                Vec3::new(len * 0.5, 12.0, 44.0),
                yaw,
                BRIDGE_STONE,
            );
        }
        let pier_top = b.deck_top - 40.0;
        let pier_bottom = b.bed_z - 48.0;
        if pier_top > pier_bottom + 16.0 {
            let along = (b.pier - b.a).dot(dir);
            let c = b.a + dir * along;
            push_obb_brush(
                out,
                c.extend((pier_top + pier_bottom) * 0.5),
                Vec3::new(40.0, b.half_width - 32.0, (pier_top - pier_bottom) * 0.5),
                yaw,
                BRIDGE_STONE,
            );
        }
    }
    // HQ vehicle revetments and Rail Depot loading platform + access ramps (twin rail tracks are
    // placed as modular `rail_track.glb` instances by `dressing::stock_dressing`).
    for obb in terrain::hq_revetments() {
        push_ground_wall(t, out, &obb, 96.0, REVETMENT);
    }
    let plat = terrain::depot_platform();
    push_ground_wall(t, out, &plat, 44.0, PLATFORM);
    for sign in [-1.0f32, 1.0] {
        let ramp = Obb::new(
            plat.c + Vec2::new(0.0, sign * (plat.half.y + 56.0)),
            Vec2::new(plat.half.x - 8.0, 56.0),
            0.0,
        );
        push_ground_wall(t, out, &ramp, 20.0, PLATFORM);
    }

    // River water surface volume (CONTENTS_WATER, animated `textures/liquids_sd/siwa_water`) and
    // north/south fortified river-end barriers sealing the map edges.
    push_river_water_brushes(out);
    push_river_end_barriers(out);

    // Waist-high cover walls flanking each contested square.
    for (_, site_id, road_name, _, _) in CAPTURE_SITES {
        let s = site(site_id);
        let road = t.road(road_name);
        let k0 = road.closest(s.center);
        let tangent = road.tangent(k0);
        let yaw = tangent.y.atan2(tangent.x);
        for (along, side) in [
            (-420.0f32, 1.0f32),
            (380.0, -1.0),
            (520.0, 1.0),
            (-560.0, -1.0),
        ] {
            let p = road.points[k0]
                + tangent * along
                + tangent.perp() * side * (road.half_width + 150.0);
            let obb = Obb::new(p, Vec2::new(128.0, 14.0), yaw);
            let blocked = t.plots.iter().any(|pl| pl.obb().overlaps(&obb, 48.0))
                || t.obstacles.iter().any(|o| o.overlaps(&obb, 48.0))
                || t.road_clear.sample(p.x, p.y) < 60.0
                || river_carve_weight(p.x, p.y) > 0.01;
            if !blocked {
                push_ground_wall(t, out, &obb, 56.0, FIELD_WALL);
                layout.keep_out.push((p, 160.0));
            }
        }
    }
    out.push_str("}\n");

    // Territories, links and capture points.
    for (id, name, lo, hi, hq) in TERRITORIES {
        let mut props = vec![
            ("classname", "territory_region".to_owned()),
            ("region_id", id.to_owned()),
            ("region_name", name.to_owned()),
            ("mins", format!("{} {} -1024", lo[0], lo[1])),
            ("maxs", format!("{} {} 4096", hi[0], hi[1])),
        ];
        if let Some(team) = hq {
            props.push(("is_hq_team", team.to_owned()));
        }
        push_entity(out, &props);
    }
    for (a, b) in TERRITORY_LINKS {
        push_entity(
            out,
            &[
                ("classname", "territory_link".to_owned()),
                ("from_region", a.to_owned()),
                ("to_region", b.to_owned()),
            ],
        );
    }
    for (region, site_id, road_name, point, radius) in CAPTURE_SITES {
        let c = site(site_id).center;
        let z = t.height.sample(c.x, c.y);
        push_entity(
            out,
            &[
                ("classname", "territory_capture_point".to_owned()),
                ("region_id", region.to_owned()),
                ("point_name", point.to_owned()),
                ("origin", origin_str(c.extend(z))),
                ("radius", format!("{}", radius.round())),
            ],
        );
        layout.keep_out.push((c, radius + 80.0));
        // Tactical covered forward spawn clusters flanking the capture zone (off the main road).
        place_sector_spawns(t, out, &mut layout.keep_out, region, site_id, road_name);
    }

    // HQ spawns (8 x 8 per team) and vehicle pads (3 tanks + 3 trucks per team).
    for (team, class, sign) in [
        ("axis", "team_CTF_redspawn", -1.0f32),
        ("allies", "team_CTF_bluespawn", 1.0),
    ] {
        let cx = sign * HQ_X;
        let face = -sign;
        let angle = if face > 0.0 { 0.0 } else { 180.0 };
        for row in 0..8 {
            for col in 0..8 {
                let p = Vec2::new(
                    cx + face * (-1_240.0 + col as f32 * 120.0),
                    -420.0 + row as f32 * 120.0,
                );
                push_spawn(out, class, p, 32.0, angle);
                layout.keep_out.push((p, 80.0));
            }
        }
        for (vtype, ys) in [
            ("tank", [-1_350.0f32, -1_750.0, -2_150.0]),
            ("transport_truck", [1_350.0, 1_750.0, 2_150.0]),
        ] {
            for y in ys {
                let p = Vec2::new(cx + face * 300.0, y);
                let z = t.height.sample(p.x, p.y) + 8.0;
                push_entity(
                    out,
                    &[
                        ("classname", "vehicle_spawn".to_owned()),
                        ("vehicle_type", vtype.to_owned()),
                        ("team", team.to_owned()),
                        ("respawn_time", "30".to_owned()),
                        ("origin", origin_str(p.extend(z))),
                        ("angle", format!("{angle}")),
                    ],
                );
                layout.keep_out.push((p, 300.0));
            }
        }
    }

    // Intermission camera overlooking Millford Crossing, the river water, church and bridge.
    let cam = Vec2::new(river_x(-2_200.0) - 2_000.0, -2_200.0);
    let cam_z = t.height.sample(cam.x, cam.y) + 860.0;
    push_entity(
        out,
        &[
            ("classname", "info_player_intermission".to_owned()),
            ("origin", origin_str(cam.extend(cam_z))),
            ("angle", "45".to_owned()),
        ],
    );
}

fn lods(kind: PropKind, near: f32) -> Vec<EgwLodEntry> {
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

/// Generates `sound/maps/iron_valley.sps` (standard W:ET `speakerScript`) from the synthesized
/// terrain, river, landmarks, HQs, capture flags, and woodland groves using stock `pak0.pk3`
/// ambient audio paths only.
fn build_speaker_script(t: &Terrain, scattered: &[Scattered]) -> String {
    let mut out = String::from("speakerScript\n{\n");

    let push_loop = |out: &mut String,
                     noise: &str,
                     origin: Vec3,
                     broadcast: &str,
                     volume: i32,
                     range: i32| {
        let _ = writeln!(
            out,
            "\tspeakerDef {{\n\t\tnoise \"{noise}\"\n\t\torigin {:.1} {:.1} {:.1}\n\t\tlooped \"on\"\n\t\tbroadcast \"{broadcast}\"\n\t\tvolume {volume}\n\t\trange {range}\n\t}}\n",
            origin.x, origin.y, origin.z
        );
    };

    let push_oneshot = |out: &mut String,
                        noise: &str,
                        origin: Vec3,
                        wait_ms: i32,
                        random_ms: i32,
                        volume: i32,
                        range: i32| {
        let _ = writeln!(
            out,
            "\tspeakerDef {{\n\t\tnoise \"{noise}\"\n\t\torigin {:.1} {:.1} {:.1}\n\t\tlooped \"no\"\n\t\tbroadcast \"nopvs\"\n\t\twait {wait_ms}\n\t\trandom {random_ms}\n\t\tvolume {volume}\n\t\trange {range}\n\t}}\n",
            origin.x, origin.y, origin.z
        );
    };

    // 1. Subtle map-wide valley breeze and distant front-line battlefield ambience so the valley
    //    never feels dead silent anywhere.
    let center_z = t.height.sample(0.0, 0.0) + 128.0;
    push_loop(
        &mut out,
        "sound/world/wind_forest.wav",
        Vec3::new(0.0, 0.0, center_z),
        "global",
        58,
        1250,
    );
    push_loop(
        &mut out,
        "sound/world/war.wav",
        Vec3::new(0.0, 0.0, center_z),
        "global",
        28,
        1250,
    );

    // 2. Meandering valley river flow + louder rushing water under the three bridges.
    for idx in 0..16 {
        let y = -18_000.0 + idx as f32 * 2_400.0;
        let x = river_x(y);
        let clip = if idx % 2 == 0 {
            "sound/world/water_02.wav"
        } else {
            "sound/world/water_03.wav"
        };
        push_loop(
            &mut out,
            clip,
            Vec3::new(x, y, RIVER_WATER_Z + 18.0),
            "nopvs",
            160,
            2000,
        );
    }
    for bridge in &t.bridges {
        push_loop(
            &mut out,
            "sound/world/water_01.wav",
            Vec3::new(bridge.pier.x, bridge.pier.y, RIVER_WATER_Z + 24.0),
            "nopvs",
            175,
            1600,
        );
    }

    // 3. Flapping canvas flags at every contested capture flagpole.
    for (_, site_id, _, _, _) in CAPTURE_SITES {
        let c = site(site_id).center;
        let z = t.height.sample(c.x, c.y) + 120.0;
        push_loop(
            &mut out,
            "sound/world/flag.wav",
            c.extend(z),
            "nopvs",
            128,
            950,
        );
    }

    // 4. Radar Hill summit: exposed alpine wind, radar machinery hum, and intermittent radio static.
    let radar = site("radar_hill").center;
    let radar_z = t.height.sample(radar.x, radar.y);
    push_loop(
        &mut out,
        "sound/world/wind_mountain.wav",
        radar.extend(radar_z + 180.0),
        "nopvs",
        135,
        2800,
    );
    push_loop(
        &mut out,
        "sound/world/hum.wav",
        Vec3::new(radar.x + 220.0, radar.y - 160.0, radar_z + 80.0),
        "nopvs",
        145,
        1100,
    );
    push_loop(
        &mut out,
        "sound/world/transformer.wav",
        Vec3::new(radar.x - 200.0, radar.y + 180.0, radar_z + 72.0),
        "nopvs",
        135,
        950,
    );
    push_oneshot(
        &mut out,
        "sound/world/radio_static_01.wav",
        radar.extend(radar_z + 96.0),
        11_000,
        7_000,
        64,
        1250,
    );

    // 5. Axis HQ (west) and Allies HQ (east): command radio chatter, garage hum, radio static.
    for (sign, radio_clip, static_clip, wait_ms) in [
        (
            -1.0_f32,
            "sound/world/radio_axis.wav",
            "sound/world/radio_static_02.wav",
            14_000,
        ),
        (
            1.0_f32,
            "sound/world/radio_allies.wav",
            "sound/world/radio_static_01.wav",
            15_000,
        ),
    ] {
        let hx = sign * HQ_X;
        let hz = t.height.sample(hx, 0.0);
        push_loop(
            &mut out,
            radio_clip,
            Vec3::new(hx, 0.0, hz + 96.0),
            "nopvs",
            110,
            1200,
        );
        let garage_z = t.height.sample(hx, -900.0);
        push_loop(
            &mut out,
            "sound/world/hum.wav",
            Vec3::new(hx, -900.0, garage_z + 72.0),
            "nopvs",
            115,
            1200,
        );
        push_oneshot(
            &mut out,
            static_clip,
            Vec3::new(hx, 260.0, hz + 96.0),
            wait_ms,
            9_000,
            56,
            1250,
        );
    }

    // 6. Rail Depot switchgear hum and hillside wind off Hill 214.
    let depot = site("rail_depot").center;
    let depot_z = t.height.sample(depot.x, depot.y);
    push_loop(
        &mut out,
        "sound/world/transformer.wav",
        Vec3::new(depot.x + 260.0, depot.y, depot_z + 72.0),
        "nopvs",
        125,
        1300,
    );
    push_loop(
        &mut out,
        "sound/world/wind_mountain.wav",
        Vec3::new(depot.x - 400.0, depot.y - 600.0, depot_z + 180.0),
        "nopvs",
        95,
        2200,
    );

    // 7. Villages & farmlands: meadow crickets loops plus occasional countryside birds/dogs/roosters.
    let rural_sites = [
        ("westbrook", "sound/world/crickets_01.wav"),
        ("kesselfeld", "sound/world/crickets_02.wav"),
        ("millford_w", "sound/world/crickets_01.wav"),
        ("millford_e", "sound/world/crickets_02.wav"),
        ("hollow_farm", "sound/world/crickets_01.wav"),
        ("eastvale", "sound/world/crickets_02.wav"),
    ];
    for (site_id, cricket_clip) in rural_sites {
        let c = site(site_id).center + Vec2::new(380.0, -320.0);
        let z = t.height.sample(c.x, c.y) + 48.0;
        push_loop(&mut out, cricket_clip, c.extend(z), "nopvs", 96, 1900);
    }
    for (site_id, clip, offset, wait_ms, random_ms, vol) in [
        (
            "westbrook",
            "sound/world/pigeon.wav",
            Vec2::new(-180.0, 240.0),
            18_000,
            11_000,
            62,
        ),
        (
            "millford_w",
            "sound/world/pigeon.wav",
            Vec2::new(140.0, -210.0),
            21_000,
            12_000,
            58,
        ),
        (
            "eastvale",
            "sound/world/pigeon.wav",
            Vec2::new(200.0, 180.0),
            19_000,
            11_000,
            62,
        ),
        (
            "hollow_farm",
            "sound/world/rooster.wav",
            Vec2::new(-220.0, -160.0),
            26_000,
            14_000,
            64,
        ),
        (
            "kesselfeld",
            "sound/world/rooster.wav",
            Vec2::new(240.0, 140.0),
            28_000,
            15_000,
            60,
        ),
        (
            "westbrook",
            "sound/world/dog_01.wav",
            Vec2::new(-460.0, -340.0),
            24_000,
            14_000,
            54,
        ),
        (
            "eastvale",
            "sound/world/dog_02.wav",
            Vec2::new(460.0, -340.0),
            25_000,
            14_000,
            54,
        ),
    ] {
        let p = site(site_id).center + offset;
        let z = t.height.sample(p.x, p.y) + 64.0;
        push_oneshot(&mut out, clip, p.extend(z), wait_ms, random_ms, vol, 1250);
    }

    // 8. Woodland groves: rustling canopy leaves placed at well-spaced forest clusters.
    let mut grove_anchors: Vec<Vec2> = Vec::new();
    const MIN_GROVE_SPACING_SQ: f32 = 5_200.0 * 5_200.0;
    for s in scattered {
        if !matches!(
            s.kind,
            PropKind::TreeTall
                | PropKind::TreeWide
                | PropKind::TreeRound
                | PropKind::TreeLarge
                | PropKind::TreeSlim
        ) {
            continue;
        }
        let p = Vec2::new(s.pos.x, s.pos.y);
        if grove_anchors
            .iter()
            .all(|g| g.distance_squared(p) >= MIN_GROVE_SPACING_SQ)
        {
            grove_anchors.push(p);
            push_loop(
                &mut out,
                "sound/world/leaves.wav",
                Vec3::new(p.x, p.y, s.pos.z + 180.0),
                "nopvs",
                120,
                1900,
            );
            if grove_anchors.len() >= 14 {
                break;
            }
        }
    }

    out.push_str("}\n");
    out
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
            lod_models: lods(plot.kind, 4_000.0),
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
            lod_models: lods(s.kind, near_lod_dist),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::fs;
    use std::io::Read;

    use etgold_bsp::{EgwHeightfieldTileData, EgwManifest, EgwSurfaceTable};
    use etgold_models::{GlbLimits, GlbScene};
    use etgold_physics::{
        CONTENTS_SOLID, CollisionWorld, EgwCollisionWorld, EgwHeightfieldData, PmoveConfig,
        PmoveInput, PmovePlayerState, VehicleMoveInput, VehicleMoveState, VehicleType, VmoveConfig,
        angle_vectors, pmove, vmove,
    };
    use zip::CompressionMethod;

    use super::*;

    fn collision_world(compiled: &CompiledWorld) -> EgwCollisionWorld {
        let hf_data: Vec<EgwHeightfieldData> = compiled
            .manifest
            .tiles
            .iter()
            .zip(compiled.heightfield_files.iter())
            .map(|(meta, (_, bytes))| {
                let decoded = EgwHeightfieldTileData::decode_ehf(bytes).expect("decode EHF1");
                EgwHeightfieldData::new(meta.clone(), decoded)
            })
            .collect();
        EgwCollisionWorld::from_manifest(&compiled.manifest, hf_data)
    }

    #[test]
    fn iron_valley_compiles_validates_and_has_required_showcase_elements() {
        let compiled = compile_iron_valley().expect("compile Iron Valley");
        compiled.manifest.validate().expect("manifest validates");
        EgwManifest::parse(&compiled.manifest_toml).expect("manifest TOML re-parses");
        assert_eq!(compiled.manifest.name, IRON_VALLEY_MAP_NAME);
        assert!(!compiled.manifest.exceeds_recommended_bounds());

        // 4x4 tiled heightfields spanning 49152x49152 Quake units ([-24576, +24576]).
        assert_eq!(compiled.manifest.tiles.len(), 16);
        assert_eq!(compiled.heightfield_files.len(), 16);
        let mut decoded_tiles = Vec::with_capacity(16);
        for (idx, (tile, (_, bytes))) in compiled
            .manifest
            .tiles
            .iter()
            .zip(compiled.heightfield_files.iter())
            .enumerate()
        {
            let (tx, ty) = (idx % 4, idx / 4);
            assert_eq!(
                tile.origin_xy,
                [
                    -24_576.0 + tx as f32 * 12_288.0,
                    -24_576.0 + ty as f32 * 12_288.0
                ]
            );
            assert_eq!(tile.tile_size, 12_288.0);
            assert_eq!(tile.material_layers.len(), 4);
            assert!(tile.splat_path.is_some());
            let data = EgwHeightfieldTileData::decode_ehf(bytes).expect("decode EHF1");
            assert_eq!(data.width, IRON_VALLEY_TILE_RES);
            assert_eq!(data.height, IRON_VALLEY_TILE_RES);
            decoded_tiles.push(data);
        }

        // Seams: tile 0 right edge == tile 1 left edge; tile 0 top row == tile 4 bottom row.
        let res = IRON_VALLEY_TILE_RES as usize;
        for k in 0..res {
            assert_eq!(
                decoded_tiles[0].samples[k * res + (res - 1)],
                decoded_tiles[1].samples[k * res],
                "x seam mismatch at row {k}"
            );
            assert_eq!(
                decoded_tiles[0].samples[(res - 1) * res + k],
                decoded_tiles[4].samples[k],
                "y seam mismatch at column {k}"
            );
        }

        // 9 linked territories (2 HQs + 7 contested sectors).
        assert_eq!(compiled.manifest.territories.len(), 9);
        assert_eq!(compiled.manifest.territory_links.len(), 16);
        let territory_ids: HashSet<&str> = compiled
            .manifest
            .territories
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert!(territory_ids.contains("axis_hq"));
        assert!(territory_ids.contains("allies_hq"));
        for (a, b) in &compiled.manifest.territory_links {
            assert!(territory_ids.contains(a.as_str()), "unknown link src {a}");
            assert!(territory_ids.contains(b.as_str()), "unknown link dst {b}");
        }

        let count = |needle: &str| compiled.manifest.entity_string.matches(needle).count();
        assert!(count("\"team_CTF_redspawn\"") >= 64);
        assert!(count("\"team_CTF_bluespawn\"") >= 64);
        assert!(count("\"info_player_deathmatch\"") >= 32);
        assert_eq!(count("\"territory_capture_point\""), 8);
        assert_eq!(count("\"vehicle_spawn\""), 12);
        assert_eq!(count("\"tank\""), 6);
        assert_eq!(count("\"transport_truck\""), 6);

        // Bridge / cover brushes plus compiled col_* prop collision.
        assert!(compiled.manifest.collision_brushes.len() > 3_000);
        let instances = &compiled.manifest.instances;
        assert!(instances.len() > 3_000, "{} instances", instances.len());
        let trees = instances
            .iter()
            .filter(|i| i.model_path.contains("/tree_"))
            .count();
        assert!(trees > 1_500, "{trees} trees");
        assert!(
            instances
                .iter()
                .any(|i| i.model_path.ends_with("church.glb"))
        );

        // Stock pak0 set dressing is referenced, never bundled (#138).
        let stock_paths: HashSet<&str> = stock::MODELS.iter().map(|m| m.path).collect();
        for m in stock::MODELS {
            if m.path != stock::RADAR_TOP.path {
                assert!(
                    instances.iter().any(|i| i.model_path == m.path),
                    "no {} placed",
                    m.path
                );
            }
        }
        assert!(compiled.manifest.entity_string.contains(stock::SKY_SHADER));
        let surfaces = compiled
            .extra_files
            .iter()
            .find(|(p, _)| p == "maps/iron_valley.egwsurf")
            .map(|(_, b)| {
                EgwSurfaceTable::parse(std::str::from_utf8(b).expect("utf8")).expect("surfaces")
            })
            .expect("textured brush surfaces");
        assert!(surfaces.faces.len() > 100);
        assert_eq!(
            surfaces.faces_for(&compiled.manifest).count(),
            surfaces.faces.len()
        );

        // Bundled GLBs: 4 vehicle + 39 authored props (LOD0) + 39 LOD1; sandbag walls use the
        // stock model.
        let glbs: Vec<_> = compiled
            .extra_files
            .iter()
            .filter(|(p, _)| p.ends_with(".glb"))
            .collect();
        assert_eq!(glbs.len(), 4 + 39 + 39);
        for (path, bytes) in glbs {
            let scene = GlbScene::from_bytes(bytes, &GlbLimits::runtime_prop())
                .unwrap_or_else(|e| panic!("invalid bundled GLB {path}: {e}"));
            assert!(!scene.primitives.is_empty());
        }
        // Every authored Iron Valley prop must be placed at least once on the map.
        for kind in PropKind::ALL
            .into_iter()
            .filter(|k| k.stock_model().is_none())
        {
            let expected = kind.path();
            assert!(
                instances.iter().any(|i| i.model_path == expected),
                "authored prop not placed: {expected}"
            );
        }
        // Every generated model, splat and the command map is bundled; stock models and
        // textures are not, and no image other than splats / the command map ships.
        let files: HashSet<&str> = compiled
            .extra_files
            .iter()
            .map(|(p, _)| p.as_str())
            .collect();
        for inst in instances {
            assert!(
                files.contains(inst.model_path.as_str())
                    || stock_paths.contains(inst.model_path.as_str()),
                "{}",
                inst.model_path
            );
            for lod in &inst.lod_models {
                assert!(
                    files.contains(lod.model_path.as_str()),
                    "{}",
                    lod.model_path
                );
            }
        }
        for mat in &compiled.manifest.materials {
            assert!(
                mat.fallback_path.starts_with("textures/temperate_sd/"),
                "{}",
                mat.fallback_path
            );
            assert!(!files.contains(mat.fallback_path.as_str()));
        }
        for path in &files {
            if path.ends_with(".tga") || path.ends_with(".jpg") {
                assert!(
                    path.starts_with("maps/iron_valley/splat_")
                        || *path == COMMAND_MAP_PATH
                        || *path == GRASS_MAP_PATH,
                    "unexpected bundled image {path}"
                );
            }
        }
        for tile in &compiled.manifest.tiles {
            assert!(files.contains(tile.splat_path.as_deref().unwrap_or("")));
        }
        assert!(files.contains(COMMAND_MAP_PATH));
    }

    #[test]
    fn iron_valley_builds_valid_pk3_archive_in_temp_dir() {
        let out_dir =
            std::env::temp_dir().join(format!("etgold-modkit-iron-valley-{}", std::process::id()));
        let _ = fs::remove_dir_all(&out_dir);

        let pk3_path = build_iron_valley_showcase_pk3(&out_dir).expect("build showcase pk3");
        assert_eq!(pk3_path, out_dir.join("iron_valley.pk3"));
        assert!(pk3_path.is_file());

        let file = fs::File::open(&pk3_path).expect("open pk3");
        let mut archive = zip::ZipArchive::new(file).expect("valid zip archive");
        let mut entries = BTreeMap::new();
        for idx in 0..archive.len() {
            let mut zf = archive.by_index(idx).expect("zip entry");
            assert_eq!(zf.compression(), CompressionMethod::Deflated);
            let mut buf = Vec::new();
            zf.read_to_end(&mut buf).expect("read entry");
            let name = zf.name().expect("utf-8 entry name").into_owned();
            entries.insert(name, buf);
        }

        assert!(entries.contains_key("maps/iron_valley.egw"));
        assert!(entries.contains_key("scripts/iron_valley.arena"));
        assert!(entries.contains_key(COMMAND_MAP_PATH));
        for tile_idx in 0..16 {
            assert!(entries.contains_key(&format!("maps/iron_valley/tile_{tile_idx}.ehf")));
            assert!(entries.contains_key(&format!("maps/iron_valley/splat_{tile_idx}.tga")));
        }
        assert!(entries.contains_key("models/iron_valley/house.glb"));
        assert!(entries.contains_key("models/iron_valley/tree_tall_lod1.glb"));
        assert!(entries.contains_key("maps/iron_valley.egwsurf"));
        assert!(!entries.keys().any(|k| k.starts_with("textures/")));
        assert!(entries.contains_key("models/vehicles/tank_lod0.glb"));
        assert!(entries.contains_key("models/vehicles/transport_truck_lod0.glb"));

        let egw_text = std::str::from_utf8(&entries["maps/iron_valley.egw"]).expect("utf8 egw");
        let parsed = EgwManifest::parse(egw_text).expect("valid egw inside pk3");
        assert_eq!(parsed.territories.len(), 9);
        assert_eq!(parsed.territory_links.len(), 16);
        assert_eq!(parsed.tiles.len(), 16);

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn iron_valley_supports_pmove_vmove_and_solid_buildings() {
        let compiled = compile_iron_valley().expect("compile Iron Valley");
        let world = collision_world(&compiled);
        let ground = |x: f32, y: f32| iron_valley_height(x, y);

        // Infantry walking east across the Axis HQ spawn area.
        let start = Vec2::new(-HQ_X - 800.0, 0.0);
        let mut ps = PmovePlayerState {
            origin: start.extend(ground(start.x, start.y) + 40.0),
            ..Default::default()
        };
        let pcfg = PmoveConfig {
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
            pmove(&mut ps, &input, &world, &pcfg);
        }
        let g = ground(ps.origin.x, ps.origin.y);
        assert!(ps.origin.x > start.x + 100.0, "{:?}", ps.origin);
        assert!(
            ps.origin.z > g && ps.origin.z < g + 64.0,
            "{:?} ground {g}",
            ps.origin
        );

        // Tank driving north across the y = 0 tile seam on the Axis HQ plateau.
        let tank_start = Vec2::new(-HQ_X + 300.0, -200.0);
        let mut tank = VehicleMoveState::spawn(
            VehicleType::Tank,
            tank_start.extend(ground(tank_start.x, tank_start.y) + 24.0),
            90.0,
            0,
        );
        let vcfg = VmoveConfig::default();
        for step in 1..=160 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 127,
                right_move: 0,
                up_move: 0,
                driver_aim_angles: Vec3::new(0.0, 90.0, 0.0),
                has_driver: true,
                top_gunner_aim_angles: None,
            };
            vmove(&mut tank, &input, &world, 512, &vcfg);
        }
        assert!(
            tank.origin.y > 0.0,
            "tank should cross the y = 0 tile boundary, got {:?}",
            tank.origin
        );

        // col_* collision: house walls are solid, the ground-floor interior is open.
        let t = iron_valley_terrain();
        let house = t
            .plots
            .iter()
            .find(|p| p.kind == PropKind::House)
            .expect("a house");
        let (fwd, right, up) = angle_vectors(Vec3::new(0.0, house.yaw_deg, 0.0));
        let to_world = |l: Vec3| house.center.extend(house.z) + fwd * l.x - right * l.y + up * l.z;
        let half = Vec2::new(224.0, 176.0);
        // Left (-X) wall, clear of its single window bay at y = -32..32.
        let in_wall = to_world(Vec3::new(-half.x + 8.0, 100.0, 60.0));
        let inside = to_world(Vec3::new(60.0, -60.0, 60.0));
        assert_ne!(world.point_contents(in_wall, 0) & CONTENTS_SOLID, 0);
        assert_eq!(world.point_contents(inside, 0) & CONTENTS_SOLID, 0);

        // River beaches: every designated beach off-ramp crosses the waterline with a walkable
        // normal (`normal.z >= 0.78`, comfortably above `MIN_WALK_NORMAL = 0.70`).
        for &(yc, side, _) in &terrain::RIVER_BEACHES {
            let rx = river_x(yc);
            let mut found_walkable_shore = false;
            for step in 0..32 {
                let x = rx + side * (220.0 + step as f32 * 22.0);
                let h = t.height.sample(x, yc);
                let nz = t.height.normal(x, yc).z;
                if (RIVER_WATER_Z - 12.0..=RIVER_WATER_Z + 80.0).contains(&h) && nz >= 0.78 {
                    found_walkable_shore = true;
                    break;
                }
            }
            assert!(
                found_walkable_shore,
                "river beach at y={yc} side={side} should have a walkable shoreline ramp"
            );
        }

        // North & south river ends: solid clip barrier blocks swimming past `±RIVER_END_Y` and
        // towering mountain terrain encloses the valley behind the dam headwall.
        for sign in [-1.0_f32, 1.0] {
            let y_bar = sign * RIVER_END_Y;
            let dx_dy = (river_x(y_bar + 128.0) - river_x(y_bar - 128.0)) / 256.0;
            let out_dir = Vec2::new(sign * dx_dy, sign).normalize();
            let bar_pt = (Vec2::new(river_x(y_bar), y_bar) + out_dir * 24.0)
                .extend(RIVER_WATER_Z + 16.0);
            assert_ne!(
                world.point_contents(bar_pt, 0) & CONTENTS_SOLID,
                0,
                "river end clip barrier at sign={sign} must be solid"
            );
            let y_rim = sign * (RIVER_WATER_END_Y + 1_600.0);
            assert!(
                t.height.sample(river_x(y_rim), y_rim) > RIVER_WATER_Z + 600.0,
                "closing mountain rim behind river end sign={sign} must block the map border"
            );
        }
    }
}
