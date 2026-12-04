use std::collections::BTreeMap;

use etgold_bsp::{EgwCommandMap, EgwMaterialRef, EgwSunLight};
use etgold_physics::{SURF_GRASS, SURF_GRAVEL};

use super::compiler::{CompiledWorld, HeightfieldTileInput, WorldCompileInput, compile_world};
use crate::vehicles::build_all_vehicle_glbs;

/// Procedurally generate the original **Tank Arena** ETGold World (`.egw`) test map geometry:
/// open `32,768 × 32,768` id-unit (`±16,384`) bowl with perimeter hills, hull-down combat ridges,
/// drivable ramps, axial vehicle lanes, opposing Axis/Allies motor pools, convex cover bunkers,
/// and spawn entities for on-foot and vehicle play.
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
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: 0,
                uv_world_size: None,
            },
            EgwMaterialRef {
                name: "terrain/tank_arena_grass".to_owned(),
                ktx2_path: Some("textures/tank_arena/grass.ktx2".to_owned()),
                fallback_path: "textures/tank_arena/grass.tga".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: 0,
                uv_world_size: None,
            },
        ],
        grass_mask_path: None,
        grass_layers: Vec::new(),
        generate_preview_glb: true,
        model_sources: BTreeMap::new(),
        model_search_dirs: Vec::new(),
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
    let nx = x / HALF;
    let ny = y / HALF;
    let radial = (nx * nx + ny * ny).sqrt();

    // Bowl rim rises smoothly near the arena perimeter (`r > 0.72`).
    let rim = if radial > 0.72 {
        let t = ((radial - 0.72) / 0.28).clamp(0.0, 1.0);
        t * t * 760.0
    } else {
        0.0
    };

    let highway_flatten = (y.abs() / 1600.0).clamp(0.0, 1.0);
    let ridges = 96.0
        * (nx * std::f32::consts::TAU).cos()
        * (ny * std::f32::consts::PI).sin().abs()
        * highway_flatten;

    let center_r = (x * x + y * y).sqrt();
    let center_ramp = if center_r < 2400.0 {
        let t = 1.0 - (center_r / 2400.0);
        t * 144.0
    } else {
        0.0
    };

    let raw_height = (rim + ridges + center_ramp).clamp(-64.0, 960.0);

    // Flatten opposing motor pools to z = 0 with a 1024-unit graded apron.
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
    out.push_str("// Original ETGold Tank Arena test map geometry\n{\n");
    out.push_str("\"classname\" \"worldspawn\"\n");
    out.push_str("\"message\" \"Tank Arena\"\n");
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

pub(super) fn push_axis_box_brush(out: &mut String, mins: [f32; 3], maxs: [f32; 3], shader: &str) {
    let [x0, y0, z0] = mins;
    let [x1, y1, z1] = maxs;
    out.push_str("{\n");
    // Outward normal convention `(p2 - p0).cross(p1 - p0)`.
    out.push_str(&format!(
        "( {x1} {y0} {z0} ) ( {x1} {y0} {z1} ) ( {x1} {y1} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x0} {y1} {z0} ) ( {x0} {y0} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    out.push_str(&format!(
        "( {x0} {y1} {z0} ) ( {x1} {y1} {z0} ) ( {x0} {y1} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x0} {y0} {z1} ) ( {x1} {y0} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    out.push_str(&format!(
        "( {x0} {y0} {z1} ) ( {x0} {y1} {z1} ) ( {x1} {y0} {z1} ) {shader} 0 0 0 1 1\n"
    ));
    out.push_str(&format!(
        "( {x0} {y0} {z0} ) ( {x1} {y0} {z0} ) ( {x0} {y1} {z0} ) {shader} 0 0 0 1 1\n"
    ));
    out.push_str("}\n");
}
