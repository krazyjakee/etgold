//! Procedural 128-player showcase ETGold World (`.egw`) generator: **Iron Valley** (#56).
//!
//! Produces a 100% original, deterministic `16,384 × 16,384` Quake-unit battlefield
//! (`2 × 2` tiled `8,192 × 8,192` `EHF1` heightfields) featuring:
//! - Flanking valley ridges, a central meandering river with three graded crossings, and leveled
//!   Axis (west) and Allies (east) headquarters / motor-pool plateaus.
//! - 5 linked strategic territory regions (`axis_hq`, `north_ridge`, `central_bridge`,
//!   `south_depot`, `allies_hq`) connected by an 8-edge tactical graph.
//! - 64+ player spawn points per team (`team_CTF_redspawn` / `team_CTF_bluespawn`) for full
//!   128-player matches, plus deathmatch and intermission spawns.
//! - Axis and Allies `vehicle_spawn` tank & transport-truck pads with bundled vehicle `.glb`s.
//! - Convex concrete cover brushes and original procedural glTF 2.0 `.glb` prop placements.
//!
//! Zero copyrighted W:ET assets are referenced or bundled.

use std::path::{Path, PathBuf};

use etgold_bsp::{
    EgwCommandMap, EgwInstance, EgwManifest, EgwMaterialRef, EgwSunLight, EgwTerritoryRegion,
};
use etgold_physics::{SURF_GRASS, SURF_GRAVEL};
use glam::Vec3;

use crate::ModkitError;
use crate::vehicles::build_all_vehicle_glbs;
use crate::world::{
    CompiledWorld, HeightfieldTileInput, WorldCompileInput, compile_world, write_compiled_world_pk3,
};

/// Map stem for the 128-player showcase world.
pub const IRON_VALLEY_MAP_NAME: &str = "iron_valley";
/// Half-extent of the `16,384 × 16,384` Quake-unit battlefield (`[-8192, +8192]`).
pub const IRON_VALLEY_HALF_EXTENT: f32 = 8_192.0;
/// Side length of each tile in the `2 × 2` heightfield grid (`8,192 × 8,192`).
pub const IRON_VALLEY_TILE_SIZE: f32 = 8_192.0;
/// Sample resolution per tile axis (`65 × 65` = `128`-unit grid spacing).
pub const IRON_VALLEY_TILE_RES: u32 = 65;
/// Minimum heightfield Z elevation mapped to `0`.
pub const IRON_VALLEY_MIN_Z: f32 = -192.0;
/// Maximum heightfield Z elevation mapped to `u16::MAX`.
pub const IRON_VALLEY_MAX_Z: f32 = 1_024.0;

const PROP_BUNKER_PATH: &str = "models/props/iron_valley/bunker_bastion.glb";
const PROP_BARRIER_PATH: &str = "models/props/iron_valley/sandbag_wall.glb";
const PROP_TOWER_PATH: &str = "models/props/iron_valley/watchtower.glb";

const IRON_VALLEY_ARENA_SCRIPT: &str = "{\n\
    map             \"iron_valley\"\n\
    longname        \"Iron Valley (128p Showcase)\"\n\
    type            \"wolfmp wolfsw wolflms\"\n\
    timelimit       30\n\
    axisRespawnTime     15\n\
    alliedRespawnTime   15\n\
    briefing        \"128-player ETGold Native showcase across a 2x2 tiled river valley with five linked territory sectors, armored crossings, and original props.\"\n\
    axiswintext     \"Axis forces secured Iron Valley.\"\n\
    alliedwintext   \"Allied forces liberated Iron Valley.\"\n\
    mapposition_x   500\n\
    mapposition_y   500\n\
}\n";

/// Compile the original 128-player **Iron Valley** showcase world (`.egw`) and all bundled
/// heightfields, original `.glb` props, vehicle models, and `.arena` metadata.
pub fn compile_iron_valley() -> Result<CompiledWorld, String> {
    let tiles = build_iron_valley_tiles();
    let map_source = build_iron_valley_trenchbroom_map();
    let instances = build_iron_valley_instances();

    let input = WorldCompileInput {
        name: IRON_VALLEY_MAP_NAME.to_owned(),
        trenchbroom_map: Some(map_source),
        heightfields: tiles,
        instances,
        sun: EgwSunLight {
            direction: [-0.42, -0.36, -0.833],
            color: [1.0, 0.95, 0.86],
            intensity: 3.1,
            ambient: [0.22, 0.25, 0.31],
        },
        command_map: Some(EgwCommandMap {
            image_path: "levelshots/iron_valley_cc.tga".to_owned(),
            world_mins_xy: [-IRON_VALLEY_HALF_EXTENT, -IRON_VALLEY_HALF_EXTENT],
            world_maxs_xy: [IRON_VALLEY_HALF_EXTENT, IRON_VALLEY_HALF_EXTENT],
        }),
        materials: vec![
            EgwMaterialRef {
                name: "terrain/iron_valley_dirt".to_owned(),
                ktx2_path: Some("textures/iron_valley/dirt.ktx2".to_owned()),
                fallback_path: "textures/iron_valley/dirt.tga".to_owned(),
                normal_ktx2_path: Some("textures/iron_valley/dirt_n.ktx2".to_owned()),
                normal_fallback_path: Some("textures/iron_valley/dirt_n.tga".to_owned()),
            },
            EgwMaterialRef {
                name: "terrain/iron_valley_grass".to_owned(),
                ktx2_path: Some("textures/iron_valley/grass.ktx2".to_owned()),
                fallback_path: "textures/iron_valley/grass.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
            },
            EgwMaterialRef {
                name: "terrain/iron_valley_rock".to_owned(),
                ktx2_path: Some("textures/iron_valley/rock.ktx2".to_owned()),
                fallback_path: "textures/iron_valley/rock.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
            },
        ],
        generate_preview_glb: false,
    };

    let mut compiled = compile_world(&input)?;
    compiled.manifest.territories = build_iron_valley_territories();
    compiled.manifest.territory_links = build_iron_valley_territory_links();
    compiled.manifest_toml = compiled
        .manifest
        .to_manifest_string()
        .map_err(|e| format!("failed to serialize iron_valley .egw manifest: {e}"))?;
    compiled.manifest = EgwManifest::parse(&compiled.manifest_toml)
        .map_err(|e| format!("iron_valley .egw manifest failed validation: {e}"))?;

    compiled.extra_files.push((
        "scripts/iron_valley.arena".to_owned(),
        IRON_VALLEY_ARENA_SCRIPT.as_bytes().to_vec(),
    ));
    for bundle in build_all_vehicle_glbs()? {
        compiled
            .extra_files
            .push((bundle.lod0_path, bundle.lod0_bytes));
        compiled
            .extra_files
            .push((bundle.lod1_path, bundle.lod1_bytes));
    }
    compiled
        .extra_files
        .push((PROP_BUNKER_PATH.to_owned(), build_bunker_bastion_glb()?));
    compiled
        .extra_files
        .push((PROP_BARRIER_PATH.to_owned(), build_sandbag_wall_glb()?));
    compiled
        .extra_files
        .push((PROP_TOWER_PATH.to_owned(), build_watchtower_glb()?));

    Ok(compiled)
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

/// Deterministic Z-up elevation function for **Iron Valley** (`16,384 × 16,384` Quake units).
///
/// Continuous across tile boundaries (`x = 0`, `y = 0`) so all four tiles share identical border
/// height samples.
#[must_use]
pub fn iron_valley_height(x: f32, y: f32) -> f32 {
    let y_rim_t = ((y.abs() - 4_200.0) / 3_992.0).clamp(0.0, 1.0);
    let valley_walls = y_rim_t * y_rim_t * 780.0;

    let x_rim_t = ((x.abs() - 7_200.0) / 992.0).clamp(0.0, 1.0);
    let end_walls = x_rim_t * x_rim_t * 320.0;

    // Gentle meandering river valley down the center (`x ≈ 0`).
    let river_center = 640.0 * (y / 3_200.0).sin();
    let river_dx = (x - river_center).abs();
    let river_t = (1.0 - river_dx / 960.0).clamp(0.0, 1.0);
    let river_dip = -(river_t * river_t * (3.0 - 2.0 * river_t)) * 112.0;

    // Contested mid-field flanking hills around `|x| ≈ 2800`.
    let ridge_env = (1.0 - ((x.abs() - 2_800.0).abs() / 2_200.0)).clamp(0.0, 1.0);
    let ridge_wave = 140.0 * ((y / 2_200.0) * std::f32::consts::PI).cos().abs() * ridge_env;

    // Grade the three east-west crossing corridors (`y = -2600, 0, +2600`) for vehicle access.
    let mut lane_mask = 1.0f32;
    for lane_y in [-2_600.0f32, 0.0, 2_600.0] {
        let t = ((y - lane_y).abs() - 260.0) / 420.0;
        let s = smoothstep01(t);
        lane_mask = lane_mask.min(s);
    }

    let blended_river = river_dip * lane_mask;
    let blended_ridges = ridge_wave * (0.25 + 0.75 * lane_mask);
    let raw_height = (16.0 + valley_walls + end_walls + blended_river + blended_ridges)
        .clamp(IRON_VALLEY_MIN_Z, IRON_VALLEY_MAX_Z);

    // Flatten opposing Axis (west) and Allies (east) HQ staging plateaus to `z = 16.0`.
    let hq_blend = |center_x: f32| -> f32 {
        let dx = ((x - center_x).abs() - 1_100.0).max(0.0);
        let dy = (y.abs() - 2_200.0).max(0.0);
        let dist = dx.hypot(dy);
        smoothstep01(dist / 768.0)
    };
    let hq_mask = hq_blend(-6_000.0).min(hq_blend(6_000.0));
    (16.0 + (raw_height - 16.0) * hq_mask).clamp(IRON_VALLEY_MIN_Z, IRON_VALLEY_MAX_Z)
}

fn smoothstep01(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn build_iron_valley_tiles() -> Vec<HeightfieldTileInput> {
    let origins = [
        [-IRON_VALLEY_HALF_EXTENT, -IRON_VALLEY_HALF_EXTENT],
        [0.0, -IRON_VALLEY_HALF_EXTENT],
        [-IRON_VALLEY_HALF_EXTENT, 0.0],
        [0.0, 0.0],
    ];
    let layers = vec![
        "terrain/iron_valley_dirt".to_owned(),
        "terrain/iron_valley_grass".to_owned(),
        "terrain/iron_valley_rock".to_owned(),
    ];
    let res = IRON_VALLEY_TILE_RES;
    let span = IRON_VALLEY_MAX_Z - IRON_VALLEY_MIN_Z;

    origins
        .into_iter()
        .map(|origin_xy| {
            let mut samples = Vec::with_capacity((res * res) as usize);
            for iy in 0..res {
                let v = iy as f32 / (res - 1) as f32;
                let wy = origin_xy[1] + v * IRON_VALLEY_TILE_SIZE;
                for ix in 0..res {
                    let u = ix as f32 / (res - 1) as f32;
                    let wx = origin_xy[0] + u * IRON_VALLEY_TILE_SIZE;
                    let z = iron_valley_height(wx, wy).clamp(IRON_VALLEY_MIN_Z, IRON_VALLEY_MAX_Z);
                    let norm = ((z - IRON_VALLEY_MIN_Z) / span).clamp(0.0, 1.0);
                    samples.push((norm * f32::from(u16::MAX)).round() as u16);
                }
            }
            HeightfieldTileInput {
                origin_xy,
                tile_size: IRON_VALLEY_TILE_SIZE,
                min_z: IRON_VALLEY_MIN_Z,
                max_z: IRON_VALLEY_MAX_Z,
                resolution: res,
                samples,
                surface_flags: SURF_GRAVEL | SURF_GRASS,
                splat_path: None,
                material_layers: layers.clone(),
            }
        })
        .collect()
}

fn build_iron_valley_territories() -> Vec<EgwTerritoryRegion> {
    vec![
        EgwTerritoryRegion {
            id: "axis_hq".to_owned(),
            name: "Axis West Depot".to_owned(),
            mins: [-8_192.0, -4_096.0, -256.0],
            maxs: [-4_400.0, 4_096.0, 1_280.0],
            is_hq_team: Some("axis".to_owned()),
        },
        EgwTerritoryRegion {
            id: "north_ridge".to_owned(),
            name: "North Radar Ridge".to_owned(),
            mins: [-3_600.0, 1_600.0, -256.0],
            maxs: [3_600.0, 5_600.0, 1_280.0],
            is_hq_team: None,
        },
        EgwTerritoryRegion {
            id: "central_bridge".to_owned(),
            name: "Iron Valley Bridge".to_owned(),
            mins: [-3_200.0, -1_600.0, -256.0],
            maxs: [3_200.0, 1_600.0, 1_280.0],
            is_hq_team: None,
        },
        EgwTerritoryRegion {
            id: "south_depot".to_owned(),
            name: "South Rail Yard".to_owned(),
            mins: [-3_600.0, -5_600.0, -256.0],
            maxs: [3_600.0, -1_600.0, 1_280.0],
            is_hq_team: None,
        },
        EgwTerritoryRegion {
            id: "allies_hq".to_owned(),
            name: "Allies East Airfield".to_owned(),
            mins: [4_400.0, -4_096.0, -256.0],
            maxs: [8_192.0, 4_096.0, 1_280.0],
            is_hq_team: Some("allies".to_owned()),
        },
    ]
}

fn build_iron_valley_territory_links() -> Vec<(String, String)> {
    [
        ("axis_hq", "north_ridge"),
        ("axis_hq", "central_bridge"),
        ("axis_hq", "south_depot"),
        ("north_ridge", "central_bridge"),
        ("central_bridge", "south_depot"),
        ("north_ridge", "allies_hq"),
        ("central_bridge", "allies_hq"),
        ("south_depot", "allies_hq"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_owned(), b.to_owned()))
    .collect()
}

fn build_iron_valley_trenchbroom_map() -> String {
    let mut out = String::new();
    out.push_str("// Original ETGold Iron Valley 128p showcase geometry (#56)\n{\n");
    out.push_str("\"classname\" \"worldspawn\"\n");
    out.push_str("\"message\" \"Iron Valley\"\n");

    // Concrete cover walls & bridge parapets rooted cleanly into the terrain.
    for (cx, cy, hx, hy, height) in [
        // Central Iron Bridge parapets (y = +-280, open lane between)
        (-360.0f32, 280.0f32, 320.0f32, 32.0f32, 96.0f32),
        (360.0, 280.0, 320.0, 32.0, 96.0),
        (-360.0, -280.0, 320.0, 32.0, 96.0),
        (360.0, -280.0, 320.0, 32.0, 96.0),
        // Sector cover bastions (north_ridge, central_bridge approaches, south_depot)
        (-1_400.0, 2_600.0, 48.0, 220.0, 112.0),
        (1_400.0, 2_600.0, 48.0, 220.0, 112.0),
        (-1_500.0, 0.0, 48.0, 240.0, 128.0),
        (1_500.0, 0.0, 48.0, 240.0, 128.0),
        (-1_400.0, -2_600.0, 48.0, 220.0, 112.0),
        (1_400.0, -2_600.0, 48.0, 220.0, 112.0),
        // HQ motor-pool blast walls
        (-5_050.0, 1_650.0, 384.0, 48.0, 144.0),
        (-5_050.0, -1_650.0, 384.0, 48.0, 144.0),
        (5_050.0, 1_650.0, 384.0, 48.0, 144.0),
        (5_050.0, -1_650.0, 384.0, 48.0, 144.0),
    ] {
        let base_z = iron_valley_height(cx, cy);
        push_axis_box_brush(
            &mut out,
            [cx - hx, cy - hy, base_z - 32.0],
            [cx + hx, cy + hy, base_z + height],
            "textures/common/col_concrete",
        );
    }
    out.push_str("}\n");

    // 64 Axis spawns (8x8 grid on west HQ plateau) + 64 Allies spawns (8x8 grid on east HQ).
    for row in 0..8 {
        let y = -1_400 + row * 400;
        for col in 0..8 {
            let axis_x = -6_850 + col * 150;
            let axis_z = (iron_valley_height(axis_x as f32, y as f32) + 32.0).round() as i32;
            push_point_entity(&mut out, "team_CTF_redspawn", axis_x, y, axis_z, 0);

            let allies_x = 5_800 + col * 150;
            let allies_z = (iron_valley_height(allies_x as f32, y as f32) + 32.0).round() as i32;
            push_point_entity(&mut out, "team_CTF_bluespawn", allies_x, y, allies_z, 180);
        }
    }

    // Deathmatch & intermission spawns.
    for (x, y, angle) in [
        (-5_100, 0, 0),
        (5_100, 0, 180),
        (0, -2_600, 90),
        (0, 2_600, 270),
    ] {
        let z = (iron_valley_height(x as f32, y as f32) + 32.0).round() as i32;
        push_point_entity(&mut out, "info_player_deathmatch", x, y, z, angle);
    }
    push_point_entity(&mut out, "info_player_intermission", 0, -3_400, 520, 90);

    // Axis & Allies drivable tank and transport truck spawn pads.
    for (vtype, team, x, y, angle) in [
        ("tank", "axis", -5_300, -700, 0),
        ("tank", "axis", -5_300, 700, 0),
        ("transport_truck", "axis", -5_450, -1_300, 0),
        ("transport_truck", "axis", -5_450, 1_300, 0),
        ("tank", "allies", 5_300, -700, 180),
        ("tank", "allies", 5_300, 700, 180),
        ("transport_truck", "allies", 5_450, -1_300, 180),
        ("transport_truck", "allies", 5_450, 1_300, 180),
    ] {
        let z = (iron_valley_height(x as f32, y as f32) + 8.0).round() as i32;
        out.push_str(&format!(
            "{{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"{vtype}\"\n\
             \"team\" \"{team}\"\n\"respawn_time\" \"30\"\n\"origin\" \"{x} {y} {z}\"\n\
             \"angle\" \"{angle}\"\n}}\n"
        ));
    }

    out
}

fn push_point_entity(out: &mut String, classname: &str, x: i32, y: i32, z: i32, angle: i32) {
    out.push_str(&format!(
        "{{\n\"classname\" \"{classname}\"\n\"origin\" \"{x} {y} {z}\"\n\
         \"angle\" \"{angle}\"\n}}\n"
    ));
}

fn build_iron_valley_instances() -> Vec<EgwInstance> {
    let placements: &[(&str, f32, f32, f32, u32, bool)] = &[
        // Axis HQ bunkers & watchtowers (cluster 0)
        (PROP_BUNKER_PATH, -4_850.0, -900.0, 0.0, 0, true),
        (PROP_BUNKER_PATH, -4_850.0, 900.0, 0.0, 0, true),
        (PROP_TOWER_PATH, -5_600.0, -2_050.0, 45.0, 0, false),
        (PROP_TOWER_PATH, -5_600.0, 2_050.0, -45.0, 0, false),
        // North Radar Ridge sector (cluster 1)
        (PROP_BUNKER_PATH, 0.0, 2_950.0, 90.0, 1, true),
        (PROP_BARRIER_PATH, -900.0, 2_400.0, 15.0, 1, true),
        (PROP_BARRIER_PATH, 900.0, 2_400.0, -15.0, 1, true),
        (PROP_TOWER_PATH, 0.0, 3_400.0, 270.0, 1, false),
        // Central Iron Valley Bridge sector (cluster 2)
        (PROP_BUNKER_PATH, -1_150.0, 420.0, 0.0, 2, true),
        (PROP_BUNKER_PATH, 1_150.0, -420.0, 180.0, 2, true),
        (PROP_BARRIER_PATH, -1_950.0, -320.0, 0.0, 2, true),
        (PROP_BARRIER_PATH, -1_950.0, 320.0, 0.0, 2, true),
        (PROP_BARRIER_PATH, 1_950.0, -320.0, 180.0, 2, true),
        (PROP_BARRIER_PATH, 1_950.0, 320.0, 180.0, 2, true),
        // South Rail Yard sector (cluster 3)
        (PROP_BUNKER_PATH, 0.0, -2_950.0, 270.0, 3, true),
        (PROP_BARRIER_PATH, -900.0, -2_400.0, -15.0, 3, true),
        (PROP_BARRIER_PATH, 900.0, -2_400.0, 15.0, 3, true),
        (PROP_TOWER_PATH, 0.0, -3_400.0, 90.0, 3, false),
        // Allies HQ bunkers & watchtowers (cluster 4)
        (PROP_BUNKER_PATH, 4_850.0, -900.0, 180.0, 4, true),
        (PROP_BUNKER_PATH, 4_850.0, 900.0, 180.0, 4, true),
        (PROP_TOWER_PATH, 5_600.0, -2_050.0, 135.0, 4, false),
        (PROP_TOWER_PATH, 5_600.0, 2_050.0, -135.0, 4, false),
    ];

    placements
        .iter()
        .map(
            |&(model_path, x, y, yaw_deg, cluster, occluder)| EgwInstance {
                model_path: model_path.to_owned(),
                origin: [x, y, iron_valley_height(x, y)],
                angles_deg: [0.0, yaw_deg, 0.0],
                scale: 1.0,
                hlod_cluster: Some(cluster),
                gameplay_occluder: occluder,
                portal_area: -1,
                lod_models: Vec::new(),
            },
        )
        .collect()
}

fn push_axis_box_brush(out: &mut String, mins: [f32; 3], maxs: [f32; 3], shader: &str) {
    let [x0, y0, z0] = mins;
    let [x1, y1, z1] = maxs;
    out.push_str("{\n");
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

// -----------------------------------------------------------------------------
// Original procedural glTF 2.0 (.glb) static prop builders (id Tech 3 Z-up -> glTF +Y up)
// -----------------------------------------------------------------------------

fn build_bunker_bastion_glb() -> Result<Vec<u8>, String> {
    build_box_composite_glb(
        "bunker_bastion",
        "concrete_dark",
        [0.36, 0.36, 0.34, 1.0],
        &[
            // Main bunker plinth + roof slab with open firing slit
            (Vec3::new(-96.0, -96.0, -16.0), Vec3::new(96.0, 96.0, 52.0)),
            (
                Vec3::new(-104.0, -104.0, 88.0),
                Vec3::new(104.0, 104.0, 116.0),
            ),
            (Vec3::new(-96.0, -96.0, 52.0), Vec3::new(-56.0, -56.0, 88.0)),
            (Vec3::new(56.0, -96.0, 52.0), Vec3::new(96.0, -56.0, 88.0)),
            (Vec3::new(-96.0, 56.0, 52.0), Vec3::new(-56.0, 96.0, 88.0)),
            (Vec3::new(56.0, 56.0, 52.0), Vec3::new(96.0, 96.0, 88.0)),
        ],
    )
}

fn build_sandbag_wall_glb() -> Result<Vec<u8>, String> {
    build_box_composite_glb(
        "sandbag_wall",
        "earth_canvas",
        [0.44, 0.40, 0.31, 1.0],
        &[
            (
                Vec3::new(-24.0, -128.0, -16.0),
                Vec3::new(24.0, 128.0, 40.0),
            ),
            (Vec3::new(-18.0, -116.0, 40.0), Vec3::new(18.0, 116.0, 56.0)),
        ],
    )
}

fn build_watchtower_glb() -> Result<Vec<u8>, String> {
    build_box_composite_glb(
        "watchtower",
        "steel_olive",
        [0.25, 0.28, 0.24, 1.0],
        &[
            // Four corner legs + elevated observation platform + roof canopy
            (
                Vec3::new(-64.0, -64.0, -16.0),
                Vec3::new(-48.0, -48.0, 224.0),
            ),
            (Vec3::new(48.0, -64.0, -16.0), Vec3::new(64.0, -48.0, 224.0)),
            (Vec3::new(-64.0, 48.0, -16.0), Vec3::new(-48.0, 64.0, 224.0)),
            (Vec3::new(48.0, 48.0, -16.0), Vec3::new(64.0, 64.0, 224.0)),
            (Vec3::new(-72.0, -72.0, 144.0), Vec3::new(72.0, 72.0, 160.0)),
            (Vec3::new(-76.0, -76.0, 224.0), Vec3::new(76.0, 76.0, 238.0)),
        ],
    )
}

fn build_box_composite_glb(
    name: &str,
    mat_name: &str,
    base_color: [f32; 4],
    boxes_et: &[(Vec3, Vec3)],
) -> Result<Vec<u8>, String> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    for &(lo, hi) in boxes_et {
        // Convert id Tech 3 Z-up `(x, y, z)` to glTF `+Y` up `(x, z, -y)`.
        let x0 = lo.x;
        let x1 = hi.x;
        let y0 = lo.z;
        let y1 = hi.z;
        let z0 = -hi.y;
        let z1 = -lo.y;

        let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
            (
                [1.0, 0.0, 0.0],
                [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
            ),
            (
                [-1.0, 0.0, 0.0],
                [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
            ),
            (
                [0.0, 1.0, 0.0],
                [[x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0]],
            ),
            (
                [0.0, -1.0, 0.0],
                [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]],
            ),
            (
                [0.0, 0.0, 1.0],
                [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
            ),
            (
                [0.0, 0.0, -1.0],
                [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]],
            ),
        ];

        for (normal, quad) in faces {
            let base = positions.len() as u32;
            positions.extend_from_slice(&quad);
            normals.extend_from_slice(&[normal; 4]);
            uvs.extend_from_slice(&[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }

    if positions.is_empty() || indices.is_empty() {
        return Err(format!("prop '{name}' has no geometry"));
    }

    let mut pmin = Vec3::splat(f32::INFINITY);
    let mut pmax = Vec3::splat(f32::NEG_INFINITY);
    let mut bin = Vec::with_capacity(
        positions.len() * 12 + normals.len() * 12 + uvs.len() * 8 + indices.len() * 4,
    );

    let pos_offset = bin.len();
    for &p in &positions {
        let v = Vec3::from_array(p);
        pmin = pmin.min(v);
        pmax = pmax.max(v);
        for c in p {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let pos_len = bin.len() - pos_offset;

    let norm_offset = bin.len();
    for &n in &normals {
        for c in n {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let norm_len = bin.len() - norm_offset;

    let uv_offset = bin.len();
    for &uv in &uvs {
        for c in uv {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    let uv_len = bin.len() - uv_offset;

    let idx_offset = bin.len();
    for &idx in &indices {
        bin.extend_from_slice(&idx.to_le_bytes());
    }
    let idx_len = bin.len() - idx_offset;

    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let [r, g, b, a] = base_color;
    let json = format!(
        r#"{{"asset":{{"version":"2.0","generator":"etgold-modkit"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"name":"{name}","mesh":0}}],"materials":[{{"name":"{mat_name}","pbrMetallicRoughness":{{"baseColorFactor":[{r},{g},{b},{a}],"metallicFactor":0.15,"roughnessFactor":0.85}}}}],"meshes":[{{"name":"{name}","primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}},"indices":3,"material":0}}]}}],"buffers":[{{"byteLength":{}}}],"bufferViews":[{{"buffer":0,"byteOffset":{pos_offset},"byteLength":{pos_len},"target":34962}},{{"buffer":0,"byteOffset":{norm_offset},"byteLength":{norm_len},"target":34962}},{{"buffer":0,"byteOffset":{uv_offset},"byteLength":{uv_len},"target":34962}},{{"buffer":0,"byteOffset":{idx_offset},"byteLength":{idx_len},"target":34963}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":{},"type":"VEC3","min":[{},{},{}],"max":[{},{},{}]}},{{"bufferView":1,"componentType":5126,"count":{},"type":"VEC3"}},{{"bufferView":2,"componentType":5126,"count":{},"type":"VEC2"}},{{"bufferView":3,"componentType":5125,"count":{},"type":"SCALAR"}}]}}"#,
        bin.len(),
        positions.len(),
        clean_zero(pmin.x),
        clean_zero(pmin.y),
        clean_zero(pmin.z),
        clean_zero(pmax.x),
        clean_zero(pmax.y),
        clean_zero(pmax.z),
        normals.len(),
        uvs.len(),
        indices.len(),
    );

    let mut json_bytes = json.into_bytes();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let total_u32 = u32::try_from(total_len).map_err(|_| "GLB exceeds 4 GiB".to_owned())?;
    let json_u32 =
        u32::try_from(json_bytes.len()).map_err(|_| "GLB JSON chunk overflow".to_owned())?;
    let bin_u32 = u32::try_from(bin.len()).map_err(|_| "GLB BIN chunk overflow".to_owned())?;

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&0x4654_6C67_u32.to_le_bytes()); // "glTF"
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&json_u32.to_le_bytes());
    out.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes()); // "JSON"
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&bin_u32.to_le_bytes());
    out.extend_from_slice(&0x004E_4942_u32.to_le_bytes()); // "BIN\0"
    out.extend_from_slice(&bin);
    Ok(out)
}

fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::fs;
    use std::io::Read;

    use etgold_bsp::EgwHeightfieldTileData;
    use etgold_models::{GlbLimits, GlbScene};
    use etgold_physics::{
        EgwCollisionWorld, EgwHeightfieldData, PmoveConfig, PmoveInput, PmovePlayerState,
        VehicleMoveInput, VehicleMoveState, VehicleType, VmoveConfig, pmove, vmove,
    };
    use zip::CompressionMethod;

    use super::*;

    #[test]
    fn iron_valley_compiles_validates_and_has_required_showcase_elements() {
        let compiled = compile_iron_valley().expect("compile Iron Valley");
        compiled.manifest.validate().expect("manifest validates");
        assert_eq!(compiled.manifest.name, IRON_VALLEY_MAP_NAME);
        assert!(!compiled.manifest.exceeds_recommended_bounds());

        // 2x2 tiled heightfields spanning 16384x16384 Quake units ([-8192, +8192]).
        assert_eq!(compiled.manifest.tiles.len(), 4);
        assert_eq!(compiled.heightfield_files.len(), 4);
        let expected_origins = [
            [-8_192.0, -8_192.0],
            [0.0, -8_192.0],
            [-8_192.0, 0.0],
            [0.0, 0.0],
        ];
        let mut decoded_tiles = Vec::with_capacity(4);
        for (idx, (tile, (_, bytes))) in compiled
            .manifest
            .tiles
            .iter()
            .zip(compiled.heightfield_files.iter())
            .enumerate()
        {
            assert_eq!(tile.origin_xy, expected_origins[idx]);
            assert_eq!(tile.tile_size, 8_192.0);
            let data = EgwHeightfieldTileData::decode_ehf(bytes).expect("decode EHF1");
            assert_eq!(data.width, IRON_VALLEY_TILE_RES);
            assert_eq!(data.height, IRON_VALLEY_TILE_RES);
            decoded_tiles.push(data);
        }

        // Verify adjacent tile seam samples at x = 0 (tile 0 right edge vs tile 1 left edge).
        let res = IRON_VALLEY_TILE_RES as usize;
        for row in 0..res {
            let sw_right = decoded_tiles[0].samples[row * res + (res - 1)];
            let se_left = decoded_tiles[1].samples[row * res];
            assert_eq!(sw_right, se_left, "seam mismatch at row {row}");
        }

        // 5 linked territories (Axis HQ, Allies HQ, 3 contested sectors).
        assert_eq!(compiled.manifest.territories.len(), 5);
        assert_eq!(compiled.manifest.territory_links.len(), 8);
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

        // 64+ spawns per team + Axis/Allies tank and truck vehicle spawns.
        let red_spawns = compiled
            .manifest
            .entity_string
            .matches("\"team_CTF_redspawn\"")
            .count();
        let blue_spawns = compiled
            .manifest
            .entity_string
            .matches("\"team_CTF_bluespawn\"")
            .count();
        assert!(
            red_spawns >= 64,
            "expected >= 64 Axis spawns, got {red_spawns}"
        );
        assert!(
            blue_spawns >= 64,
            "expected >= 64 Allies spawns, got {blue_spawns}"
        );
        let vehicle_spawns = compiled
            .manifest
            .entity_string
            .matches("\"vehicle_spawn\"")
            .count();
        assert_eq!(vehicle_spawns, 8);
        assert!(compiled.manifest.entity_string.contains("\"tank\""));
        assert!(
            compiled
                .manifest
                .entity_string
                .contains("\"transport_truck\"")
        );

        // Cover brushes, prop instances, and valid bundled GLB models.
        assert!(!compiled.manifest.collision_brushes.is_empty());
        assert!(!compiled.manifest.instances.is_empty());
        let glbs: Vec<_> = compiled
            .extra_files
            .iter()
            .filter(|(p, _)| p.ends_with(".glb"))
            .collect();
        assert_eq!(glbs.len(), 7);
        for (path, bytes) in glbs {
            let scene = GlbScene::from_bytes(bytes, &GlbLimits::runtime_prop())
                .unwrap_or_else(|e| panic!("invalid bundled GLB {path}: {e}"));
            assert!(!scene.primitives.is_empty());
        }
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
        for tile_idx in 0..4 {
            assert!(entries.contains_key(&format!("maps/iron_valley/tile_{tile_idx}.ehf")));
        }
        assert!(entries.contains_key(PROP_BUNKER_PATH));
        assert!(entries.contains_key(PROP_BARRIER_PATH));
        assert!(entries.contains_key(PROP_TOWER_PATH));
        assert!(entries.contains_key("models/vehicles/tank_lod0.glb"));
        assert!(entries.contains_key("models/vehicles/transport_truck_lod0.glb"));

        let egw_text = std::str::from_utf8(&entries["maps/iron_valley.egw"]).expect("utf8 egw");
        let parsed = EgwManifest::parse(egw_text).expect("valid egw inside pk3");
        assert_eq!(parsed.territories.len(), 5);
        assert_eq!(parsed.territory_links.len(), 8);
        assert_eq!(parsed.tiles.len(), 4);

        let _ = fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn iron_valley_supports_pmove_and_vmove_across_tiled_terrain() {
        let compiled = compile_iron_valley().expect("compile Iron Valley");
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
        let world = EgwCollisionWorld::from_manifest(&compiled.manifest, hf_data);

        // Infantry movement across Axis HQ staging plateau.
        let mut ps = PmovePlayerState {
            origin: Vec3::new(-6_000.0, 0.0, 48.0),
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
        assert!(ps.origin.x > -5_900.0);
        assert!(ps.origin.z > 20.0 && ps.origin.z < 72.0);

        // Tank movement crossing the central x = 0 tile seam on the Iron Valley Bridge lane (y = 0).
        let mut tank =
            VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(-180.0, 0.0, 40.0), 0.0, 0);
        let vcfg = VmoveConfig::default();
        for step in 1..=160 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 127,
                right_move: 0,
                up_move: 0,
                driver_aim_angles: Vec3::ZERO,
                has_driver: true,
                top_gunner_aim_angles: None,
            };
            vmove(&mut tank, &input, &world, 512, &vcfg);
        }
        assert!(
            tank.origin.x > 0.0,
            "tank should cross the x = 0 tile boundary cleanly, got {:?}",
            tank.origin
        );
    }
}
