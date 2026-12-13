use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;

use etgold_bsp::{EgwHeightfieldTileData, EgwManifest, EgwSurfaceTable};
use etgold_models::{GlbLimits, GlbScene};
use etgold_physics::{
    CONTENTS_PLAYERCLIP, CONTENTS_SOLID, CollisionWorld, EgwCollisionWorld, EgwHeightfieldData,
    PmoveConfig, PmoveInput, PmovePlayerState, VehicleMoveInput, VehicleMoveState, VehicleType,
    VmoveConfig, angle_vectors, pmove, vmove,
};
use glam::{Vec2, Vec3};
use zip::CompressionMethod;

use super::props::PropKind;
use super::terrain::{HQ_X, RIVER_BEACHES, RIVER_END_Y, RIVER_WATER_END_Y, RIVER_WATER_Z, river_x};
use super::{
    COMMAND_MAP_PATH, GRASS_MAP_PATH, IRON_VALLEY_MAP_NAME, IRON_VALLEY_TILE_RES, LEVELSHOT_PATH,
    build_iron_valley_showcase_pk3, compile_iron_valley, iron_valley_height, iron_valley_terrain,
    stock,
};
use crate::world::CompiledWorld;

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

    assert_eq!(compiled.manifest.territories.len(), 9);
    assert_eq!(compiled.manifest.territory_links.len(), 12);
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
    // HQs: 3 tanks + 3 trucks + 3 light cars each; the depot's fuel-gated tank + light car;
    // a region-owned light car in every other sector (one per Millford bank).
    assert_eq!(count("\"tank\""), 7);
    assert_eq!(count("\"transport_truck\""), 6);
    assert!(count("\"light_car\"") >= 6 + 7);
    assert!(count("\"egw_objective\"") >= 8);
    assert!(count("\"misc_mg42\"") >= 4 && count("\"misc_mg42\"") <= 48);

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

    let stock_paths: HashSet<&str> = stock::MODELS
        .iter()
        .chain(stock::COMPOUND_MODELS.iter())
        .map(|m| m.path)
        .collect();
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
        .find(|(p, _)| p == "maps/ironvalley.egwsurf")
        .map(|(_, b)| {
            EgwSurfaceTable::parse(std::str::from_utf8(b).expect("utf8")).expect("surfaces")
        })
        .expect("textured brush surfaces");
    assert!(surfaces.faces.len() > 100);
    assert_eq!(
        surfaces.faces_for(&compiled.manifest).count(),
        surfaces.faces.len()
    );

    // Bundled GLBs: 4 vehicle + 2 light_car + 50 authored props (LOD0 + LOD1) + every generated
    // compound model + 2 Millford bridge spans, plus whichever optional interior decor props are
    // authored on disk (LOD0 and any LOD1); sandbag walls use the stock model.
    let compound_glbs = super::compounds::generated_glbs().expect("generated compound GLBs");
    let (decor_glbs, _) = super::compounds::load_decor_glbs(None);
    let glbs: Vec<_> = compiled
        .extra_files
        .iter()
        .filter(|(p, _)| p.ends_with(".glb"))
        .collect();
    assert_eq!(
        glbs.len(),
        4 + 2 + 50 * 2 + compound_glbs.len() + 2 + decor_glbs.len()
    );
    for (path, bytes) in glbs {
        let scene = GlbScene::from_bytes(bytes, &GlbLimits::runtime_prop())
            .unwrap_or_else(|e| panic!("invalid bundled GLB {path}: {e}"));
        assert!(!scene.primitives.is_empty());
    }
    // Every authored Iron Valley prop must be placed at least once on the map (objective
    // models are drawn through their `egw_objective` entity instead).
    for kind in PropKind::ALL
        .into_iter()
        .filter(|k| k.stock_model().is_none())
    {
        let expected = kind.path();
        assert!(
            instances.iter().any(|i| i.model_path == expected)
                || compiled.manifest.entity_string.contains(&expected),
            "authored prop not placed: {expected}"
        );
    }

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
            mat.fallback_path.starts_with("textures/temperate_sd/")
                || mat.fallback_path.starts_with("models/mapobjects/rocks_sd/"),
            "{}",
            mat.fallback_path
        );
        assert!(!files.contains(mat.fallback_path.as_str()));
    }
    for path in &files {
        if path.ends_with(".tga") || path.ends_with(".jpg") || path.ends_with(".png") {
            assert!(
                path.starts_with("maps/ironvalley/splat_")
                    || *path == LEVELSHOT_PATH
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
    assert_eq!(pk3_path, out_dir.join("ironvalley.pk3"));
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

    assert!(entries.contains_key("maps/ironvalley.egw"));
    assert!(entries.contains_key("scripts/ironvalley.arena"));
    let preview = image::load_from_memory(&entries["levelshots/ironvalley.png"])
        .expect("valid Iron Valley levelshot");
    assert_eq!((preview.width(), preview.height()), (256, 256));
    assert!(preview.color().has_alpha());
    assert!(entries.contains_key(COMMAND_MAP_PATH));
    for tile_idx in 0..16 {
        assert!(entries.contains_key(&format!("maps/ironvalley/tile_{tile_idx}.ehf")));
        assert!(entries.contains_key(&format!("maps/ironvalley/splat_{tile_idx}.tga")));
    }
    assert!(entries.contains_key("models/ironvalley/house.glb"));
    assert!(entries.contains_key("models/ironvalley/tree_tall_lod1.glb"));
    assert!(entries.contains_key("maps/ironvalley.egwsurf"));
    assert!(!entries.keys().any(|k| k.starts_with("textures/")));
    assert!(entries.contains_key("models/vehicles/tank_lod0.glb"));
    assert!(entries.contains_key("models/vehicles/transport_truck_lod0.glb"));

    let egw_text = std::str::from_utf8(&entries["maps/ironvalley.egw"]).expect("utf8 egw");
    let parsed = EgwManifest::parse(egw_text).expect("valid egw inside pk3");
    assert_eq!(parsed.territories.len(), 9);
    assert_eq!(parsed.territory_links.len(), 12);
    assert_eq!(parsed.tiles.len(), 16);

    let _ = fs::remove_dir_all(&out_dir);
}

#[test]
fn iron_valley_supports_pmove_vmove_and_solid_buildings() {
    let compiled = compile_iron_valley().expect("compile Iron Valley");
    let world = collision_world(&compiled);
    let ground = |x: f32, y: f32| iron_valley_height(x, y);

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

    let t = iron_valley_terrain();
    let house = t
        .plots
        .iter()
        .find(|p| p.kind == PropKind::House)
        .expect("a house");
    let (fwd, right, up) = angle_vectors(Vec3::new(0.0, house.yaw_deg, 0.0));
    let to_world = |l: Vec3| house.center.extend(house.z) + fwd * l.x - right * l.y + up * l.z;
    let half = Vec2::new(224.0, 176.0);
    let in_wall = to_world(Vec3::new(-half.x + 8.0, 100.0, 60.0));
    let inside = to_world(Vec3::new(60.0, -60.0, 60.0));
    assert_ne!(world.point_contents(in_wall, 0) & CONTENTS_SOLID, 0);
    assert_eq!(world.point_contents(inside, 0) & CONTENTS_SOLID, 0);

    for &(yc, side, _) in &RIVER_BEACHES {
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

    for sign in [-1.0_f32, 1.0] {
        let y_bar = sign * RIVER_END_Y;
        let dx_dy = (river_x(y_bar + 128.0) - river_x(y_bar - 128.0)) / 256.0;
        let out_dir = Vec2::new(sign * dx_dy, sign).normalize();
        let bar_pt =
            (Vec2::new(river_x(y_bar), y_bar) + out_dir * 24.0).extend(RIVER_WATER_Z + 16.0);
        // `common/clip`: blocks swimmers, boats and bots, but not bullets or line of sight.
        assert_eq!(
            world.point_contents(bar_pt, 0) & (CONTENTS_SOLID | CONTENTS_PLAYERCLIP),
            CONTENTS_PLAYERCLIP,
            "river end clip barrier at sign={sign} must be movement-only player clip"
        );
        let y_rim = sign * (RIVER_WATER_END_Y + 1_600.0);
        assert!(
            t.height.sample(river_x(y_rim), y_rim) > RIVER_WATER_Z + 600.0,
            "closing mountain rim behind river end sign={sign} must block the map border"
        );
    }
}
