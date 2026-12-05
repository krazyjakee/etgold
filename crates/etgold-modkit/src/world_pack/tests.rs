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
        let dir = std::env::temp_dir().join(format!("etgold-world-{tag}-{}", std::process::id()));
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
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).expect("open")).expect("zip");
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
    let bin = files.get("maps/test_valley.egwbin").map(Vec::as_slice);
    let egw = EgwManifest::parse_with_sidecar(egw_text, bin).expect("valid egw");
    assert_eq!(egw.name, "test_valley");
    assert_eq!(egw.tiles.len(), 2);
    assert_eq!(egw.instances.len(), 2);
    assert_eq!(egw.instances[0].lod_models.len(), 1);
    let lod1_path = &egw.instances[0].lod_models[0].model_path;
    assert_eq!(lod1_path, "models/prop_lod1.glb");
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

    let first = std::fs::read(&report.pk3).expect("read pk3");
    build_pack(&pack_dir, &out_dir).expect("rebuild");
    assert_eq!(std::fs::read(&report.pk3).expect("read pk3 again"), first);
}

#[test]
fn rejects_missing_local_assets_and_enforces_stock_allowlist() {
    let scratch = Scratch::new("missing");
    let pack_dir = scratch.0.join("bad_world");
    let out_dir = scratch.0.join("dist");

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

#[test]
fn compiles_map_props_worldspawn_overrides_auto_command_map_and_arena_levelshot() {
    let scratch = Scratch::new("trio");
    let pack_dir = scratch.0.join("ridge_watch");
    let out_dir = scratch.0.join("dist");

    let map_text = r#"
{
"classname" "worldspawn"
"message" "Worldspawn Fallback Title"
"sun_direction" "-0.5 -0.3 -0.81"
"sun_color" "255 230 204"
"sun_intensity" "2.0"
"ambient_color" "51 51 76.5"
}
{
"classname" "misc_gltf_prop"
"model" "models/crate.glb"
"origin" "256 128 0"
"angle" "90"
"lod1_model" "models/crate_lod1.glb"
"lod1_dist" "2500"
}
{
"classname" "misc_gltf_prop"
"model" "models/mapobjects/sandbags/sandbags.md3"
"origin" "-128 64 0"
}
{
"classname" "info_player_deathmatch"
"origin" "0 0 32"
}
"#;

    let manifest = r#"
[pack]
name = "ridge_watch"
version = 1

[world]
map = "ridge_watch"
trenchbroom_map = "maps/ridge_watch.map"
title = "Ridge \"Alpha\" Watch"
description = "Hold the ridge.\nPush east."
gametypes = ["wolfmp", "wolfsw"]
axis_respawntime = 22
allied_respawntime = 18
timelimit = 35
levelshot = "assets/loading.png"
allow_stock_models = true

[world.sun]
intensity = 4.0

[world.collision_proxies]
"models/mapobjects/sandbags/sandbags.md3" = "collision/sandbags_col.glb"

[[world.tiles]]
origin_xy = [-1024.0, -1024.0]
tile_size = 2048.0
resolution = 3
min_z = 0.0
max_z = 256.0
samples = [0, 16384, 32768, 8192, 32768, 49152, 16384, 49152, 65535]
"#;

    let mut png = Vec::new();
    image::RgbaImage::from_pixel(16, 16, image::Rgba([60, 110, 180, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode png");

    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    write_file(&pack_dir.join("maps/ridge_watch.map"), map_text.as_bytes());
    write_file(&pack_dir.join("assets/loading.png"), &png);
    write_file(
        &pack_dir.join("collision/sandbags_col.glb"),
        &test_prop_with_col_glb("col_rubble_bags"),
    );
    write_file(
        &pack_dir.join("src/models/crate.glb"),
        &test_prop_with_col_glb("col_wood_crate"),
    );
    write_file(
        &pack_dir.join("src/models/crate_lod1.glb"),
        &test_prop_with_col_glb("col_wood_crate"),
    );

    validate_pack(&pack_dir).expect("validate");
    let report = build_pack(&pack_dir, &out_dir).expect("build");
    let files = read_pk3(&report.pk3);

    let cc_bytes = files
        .get("levelshots/ridge_watch_cc.tga")
        .expect("auto command map tga");
    let cc_img = image::load_from_memory_with_format(cc_bytes, image::ImageFormat::Tga)
        .expect("valid cc tga");
    let cc_size = crate::command_map::DEFAULT_COMMAND_MAP_SIZE;
    assert_eq!((cc_img.width(), cc_img.height()), (cc_size, cc_size));

    let ls_bytes = files
        .get("levelshots/ridge_watch.tga")
        .expect("converted levelshot tga");
    let ls_img = image::load_from_memory_with_format(ls_bytes, image::ImageFormat::Tga)
        .expect("valid levelshot tga");
    assert_eq!((ls_img.width(), ls_img.height()), (16, 16));
    assert!(!files.contains_key("assets/loading.png"));

    let arena = std::str::from_utf8(
        files
            .get("scripts/ridge_watch.arena")
            .expect("auto arena script"),
    )
    .expect("utf8 arena");
    assert!(arena.contains("\"ridge_watch\""), "{arena}");
    assert!(arena.contains("\"Ridge 'Alpha' Watch\""), "{arena}");
    assert!(
        arena.contains("\"Hold the ridge.\\nPush east.\""),
        "{arena}"
    );
    assert!(arena.contains("\"wolfmp wolfsw\""), "{arena}");
    assert!(arena.contains("timelimit\t35"), "{arena}");
    assert!(arena.contains("axisRespawnTime\t22"), "{arena}");
    assert!(arena.contains("alliedRespawnTime\t18"), "{arena}");

    let egw_text = std::str::from_utf8(&files["maps/ridge_watch.egw"]).expect("utf8 egw");
    let bin = files.get("maps/ridge_watch.egwbin").map(Vec::as_slice);
    let egw = EgwManifest::parse_with_sidecar(egw_text, bin).expect("valid egw");
    assert_eq!(egw.instances.len(), 2);
    assert!(!egw.entity_string.contains("misc_gltf_prop"));
    assert_eq!(egw.collision_brushes.len(), 2);
    assert_eq!(egw.sun.direction, [-0.5, -0.3, -0.81]);
    assert!((egw.sun.color[0] - 1.0).abs() < 1e-4);
    assert_eq!(egw.sun.intensity, 4.0);
    let cm = egw.command_map.as_ref().expect("auto command map in egw");
    assert_eq!(cm.image_path, "levelshots/ridge_watch_cc.tga");
    assert_eq!(cm.world_mins_xy, [-1024.0, -1024.0]);
    assert_eq!(cm.world_maxs_xy, [1024.0, 1024.0]);
}

#[test]
fn rejects_missing_map_prop_missing_levelshot_and_auto_cc_without_tiles() {
    let scratch = Scratch::new("trio-errs");
    let pack_dir = scratch.0.join("bad_trio");
    let out_dir = scratch.0.join("dist");

    let bad_map = "{\n\"classname\" \"worldspawn\"\n}\n\
                   {\n\"classname\" \"misc_gltf_prop\"\n\
                    \"model\" \"models/ghost.glb\"\n\"origin\" \"0 0 0\"\n}\n";
    let manifest = "[pack]\nname = \"bad_trio\"\nversion = 1\n\
                    [world]\nmap = \"bad_trio\"\ntrenchbroom_map = \"maps/bad.map\"\n";
    write_file(&pack_dir.join("maps/bad.map"), bad_map.as_bytes());
    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    let err = build_pack(&pack_dir, &out_dir).expect_err("missing map prop must fail");
    assert!(err.to_string().contains("models/ghost.glb"), "{err}");

    let missing_ls = "[pack]\nname = \"bad_trio\"\nversion = 1\n\
                      [world]\nmap = \"bad_trio\"\nlevelshot = \"assets/missing.png\"\n";
    write_file(&pack_dir.join("pack.toml"), missing_ls.as_bytes());
    let err = validate_pack(&pack_dir).expect_err("missing levelshot must fail");
    assert!(err.to_string().contains("missing.png"), "{err}");

    let auto_no_tiles = "[pack]\nname = \"bad_trio\"\nversion = 1\n\
                         [world]\nmap = \"bad_trio\"\ncommand_map = \"auto\"\n";
    write_file(&pack_dir.join("pack.toml"), auto_no_tiles.as_bytes());
    let err = validate_pack(&pack_dir).expect_err("auto command_map without tiles must fail");
    assert!(err.to_string().contains("heightfield tile"), "{err}");
}

#[test]
fn builds_auto_sliced_heightmap_scatter_collision_and_multi_tile_preview() {
    use etgold_models::{GlbLimits, GlbScene};
    use image::{DynamicImage, GrayImage, ImageBuffer, ImageFormat, Luma, Rgba, RgbaImage};

    let scratch = Scratch::new("import-scatter");
    let pack_dir = scratch.0.join("pine_valley");
    let out_dir = scratch.0.join("dist");

    let side = 9u32;
    let mut hm_samples = Vec::with_capacity((side * side) as usize);
    for y in 0..side {
        for x in 0..side {
            hm_samples.push((y * 2048 + x * 512) as u16);
        }
    }
    let mut hm_png = Vec::new();
    DynamicImage::ImageLuma16(
        ImageBuffer::<Luma<u16>, Vec<u16>>::from_raw(side, side, hm_samples).expect("luma16"),
    )
    .write_to(&mut std::io::Cursor::new(&mut hm_png), ImageFormat::Png)
    .expect("encode heightmap png");

    let mut splat_png = Vec::new();
    RgbaImage::from_fn(16, 16, |_x, y| {
        if y >= 8 {
            Rgba([0, 255, 0, 0])
        } else {
            Rgba([255, 0, 0, 0])
        }
    })
    .write_to(&mut std::io::Cursor::new(&mut splat_png), ImageFormat::Png)
    .expect("encode splat png");

    let mut density_png = Vec::new();
    DynamicImage::ImageLuma8(GrayImage::from_fn(16, 16, |x, _y| {
        Luma([if x >= 8 { 255 } else { 0 }])
    }))
    .write_to(
        &mut std::io::Cursor::new(&mut density_png),
        ImageFormat::Png,
    )
    .expect("encode density png");

    let map_text = r#"
{
"classname" "worldspawn"
{
( 400 400 0 ) ( 400 600 0 ) ( 400 400 128 ) col_concrete 0 0 0 1 1
( 600 400 0 ) ( 600 400 128 ) ( 600 600 0 ) col_concrete 0 0 0 1 1
( 400 400 0 ) ( 400 400 128 ) ( 600 400 0 ) col_concrete 0 0 0 1 1
( 400 600 0 ) ( 600 600 0 ) ( 400 600 128 ) col_concrete 0 0 0 1 1
( 400 400 0 ) ( 600 400 0 ) ( 400 600 0 ) col_concrete 0 0 0 1 1
( 400 400 128 ) ( 400 600 128 ) ( 600 400 128 ) col_concrete 0 0 0 1 1
}
}
{
"classname" "info_player_deathmatch"
"origin" "1024 1024 64"
}
{
"classname" "vehicle_spawn"
"origin" "1536 512 64"
}
"#;

    let manifest = r#"
[pack]
name = "pine_valley"
version = 1

[world]
map = "pine_valley"
trenchbroom_map = "maps/pine_valley.map"

[world.heightmap]
image = "terrain/height.png"
origin_xy = [-2048.0, -2048.0]
world_size = 4096.0
tiles_per_side = 2
min_z = 0.0
max_z = 256.0
splat_image = "terrain/splat.png"
material_layers = ["terrain/dirt", "terrain/grass"]

[[world.scatter]]
name = "ne_pines"
seed = 2026
density_mask = "terrain/forest_mask.png"
splat_channel = 1
min_spacing = 256.0
max_slope_deg = 45.0
clearance = 192.0
scale_range = [0.9, 1.1]

[[world.scatter.props]]
model = "models/pine.glb"
weight = 1.0
"#;

    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    write_file(&pack_dir.join("maps/pine_valley.map"), map_text.as_bytes());
    write_file(&pack_dir.join("terrain/height.png"), &hm_png);
    write_file(&pack_dir.join("terrain/splat.png"), &splat_png);
    write_file(&pack_dir.join("terrain/forest_mask.png"), &density_png);
    write_file(
        &pack_dir.join("src/models/pine.glb"),
        &test_prop_with_col_glb("col_wood_trunk"),
    );

    validate_pack(&pack_dir).expect("validate pack");
    let report = build_pack(&pack_dir, &out_dir).expect("build pack");
    let files = read_pk3(&report.pk3);

    for idx in 0..4 {
        assert!(files.contains_key(&format!("maps/pine_valley/tile_{idx}.ehf")));
        assert!(files.contains_key(&format!("maps/pine_valley/splat_{idx}.tga")));
    }
    assert!(!files.contains_key("terrain/height.png"));
    assert!(!files.contains_key("terrain/forest_mask.png"));

    let t0 = EgwHeightfieldTileData::decode_ehf(&files["maps/pine_valley/tile_0.ehf"])
        .expect("decode tile 0");
    let t1 = EgwHeightfieldTileData::decode_ehf(&files["maps/pine_valley/tile_1.ehf"])
        .expect("decode tile 1");
    let r = t0.width as usize;
    for j in 0..r {
        assert_eq!(t0.samples[j * r + (r - 1)], t1.samples[j * r]);
    }

    let egw_text = std::str::from_utf8(&files["maps/pine_valley.egw"]).expect("utf8 egw");
    let bin = files.get("maps/pine_valley.egwbin").map(Vec::as_slice);
    let egw = EgwManifest::parse_with_sidecar(egw_text, bin).expect("valid egw");
    assert_eq!(egw.tiles.len(), 4);
    assert!(
        !egw.instances.is_empty(),
        "scatter must populate instances in NE quadrant"
    );
    assert_eq!(egw.collision_brushes.len(), 1 + egw.instances.len());

    let world = EgwCollisionWorld::from_manifest(&egw, Vec::new());
    for inst in &egw.instances {
        assert_eq!(inst.model_path, "models/pine.glb");
        let p = Vec3::from_array(inst.origin);
        let spawn_d = ((p.x - 1024.0).powi(2) + (p.y - 1024.0).powi(2)).sqrt();
        let veh_d = ((p.x - 1536.0).powi(2) + (p.y - 512.0).powi(2)).sqrt();
        assert!(
            spawn_d >= 192.0 - 1e-2,
            "spawn clearance violated: {spawn_d}"
        );
        assert!(veh_d >= 192.0 - 1e-2, "vehicle clearance violated: {veh_d}");
        assert_ne!(
            world.point_contents(p + Vec3::new(0.0, 0.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );
    }

    let first_pk3 = std::fs::read(&report.pk3).expect("read pk3");
    build_pack(&pack_dir, &out_dir).expect("rebuild pk3");
    assert_eq!(std::fs::read(&report.pk3).expect("reread pk3"), first_pk3);

    let preview_path = scratch.0.join("preview/pine_valley_terrain.glb");
    crate::build_terrain_preview_for_pack(&pack_dir, &preview_path, Some(5))
        .expect("build terrain preview");
    let glb_bytes = std::fs::read(&preview_path).expect("read preview glb");
    let mut scene =
        GlbScene::from_bytes(&glb_bytes, &GlbLimits::default()).expect("parse preview glb");
    assert_eq!(scene.primitives[0].positions.len(), 4 * 5 * 5);
    scene.convert_to_id_tech_axes();
    let (lo, hi) = scene.bounds().expect("preview bounds");
    assert!((lo.x + 2048.0).abs() < 1e-2);
    assert!((lo.y + 2048.0).abs() < 1e-2);
    assert!((hi.x - 2048.0).abs() < 1e-2);
    assert!((hi.y - 2048.0).abs() < 1e-2);
}

#[test]
fn builds_world_pack_with_bounds_water_skybox_3d_probes_and_cutouts() {
    use etgold_bsp::egw::{EgwHeightfieldCutoutMask, EgwProbeGrid, EgwSkybox3d};
    use etgold_bsp::parse_entities;
    use etgold_physics::{
        CONTENTS_WATER, EgwHeightfieldData, MASK_PLAYERSOLID, MASK_SOLID, STAND_MAXS, STAND_MINS,
    };
    use image::{GrayImage, ImageFormat, Luma};

    let scratch = Scratch::new("shared-features");
    let pack_dir = scratch.0.join("bunker_fjord");
    let out_dir = scratch.0.join("dist");

    let map_text = r#"
{
"classname" "worldspawn"
"message" "Bunker Fjord"
{
( -192 -192 128 ) ( -192 192 128 ) ( -192 -192 160 ) textures/town_wall/town_c38a 0 0 0 1 1
( 192 -192 128 ) ( 192 -192 160 ) ( 192 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 128 ) ( -192 -192 160 ) ( 192 -192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 192 128 ) ( 192 192 128 ) ( -192 192 160 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 128 ) ( 192 -192 128 ) ( -192 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 160 ) ( -192 192 160 ) ( 192 -192 160 ) textures/town_roof/roof_c02 0 0 0 1 1
}
{
( -192 -192 0 ) ( -192 192 0 ) ( -192 -192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 -192 0 ) ( -160 -192 128 ) ( -160 192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 0 ) ( -192 -192 128 ) ( -160 -192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 192 0 ) ( -160 192 0 ) ( -192 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -192 -192 0 ) ( -160 -192 0 ) ( -192 192 0 ) textures/common/caulk 0 0 0 1 1
( -192 -192 128 ) ( -192 192 128 ) ( -160 -192 128 ) textures/common/caulk 0 0 0 1 1
}
{
( 160 -192 0 ) ( 160 192 0 ) ( 160 -192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( 192 -192 0 ) ( 192 -192 128 ) ( 192 192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 -192 0 ) ( 160 -192 128 ) ( 192 -192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 192 0 ) ( 192 192 0 ) ( 160 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 -192 0 ) ( 192 -192 0 ) ( 160 192 0 ) textures/common/caulk 0 0 0 1 1
( 160 -192 128 ) ( 160 192 128 ) ( 192 -192 128 ) textures/common/caulk 0 0 0 1 1
}
{
( -160 -192 0 ) ( -160 -160 0 ) ( -160 -192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 -192 0 ) ( 160 -192 128 ) ( 160 -160 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 -192 0 ) ( -160 -192 128 ) ( 160 -192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 -160 0 ) ( 160 -160 0 ) ( -160 -160 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 -192 0 ) ( 160 -192 0 ) ( -160 -160 0 ) textures/common/caulk 0 0 0 1 1
( -160 -192 128 ) ( -160 -160 128 ) ( 160 -192 128 ) textures/common/caulk 0 0 0 1 1
}
{
( -160 160 0 ) ( -160 192 0 ) ( -160 160 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( 160 160 0 ) ( 160 160 128 ) ( 160 192 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 160 0 ) ( -160 160 128 ) ( 160 160 0 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 192 0 ) ( 160 192 0 ) ( -160 192 128 ) textures/town_wall/town_c38a 0 0 0 1 1
( -160 160 0 ) ( 160 160 0 ) ( -160 192 0 ) textures/common/caulk 0 0 0 1 1
( -160 160 128 ) ( -160 192 128 ) ( 160 160 128 ) textures/common/caulk 0 0 0 1 1
}
}
{
"classname" "light"
"origin" "0 0 80"
"light" "300"
"_color" "1.0 0.8 0.4"
}
{
"classname" "func_interior_probe"
{
( -512 -512 0 ) ( -512 512 0 ) ( -512 -512 256 ) textures/common/trigger 0 0 0 1 1
( 512 -512 0 ) ( 512 -512 256 ) ( 512 512 0 ) textures/common/trigger 0 0 0 1 1
( -512 -512 0 ) ( -512 -512 256 ) ( 512 -512 0 ) textures/common/trigger 0 0 0 1 1
( -512 512 0 ) ( 512 512 0 ) ( -512 512 256 ) textures/common/trigger 0 0 0 1 1
( -512 -512 0 ) ( 512 -512 0 ) ( -512 512 0 ) textures/common/trigger 0 0 0 1 1
( -512 -512 256 ) ( -512 512 256 ) ( 512 -512 256 ) textures/common/trigger 0 0 0 1 1
}
}
{
"classname" "func_portal_area"
"area_id" "0"
{
( -192 -192 0 ) ( -192 192 0 ) ( -192 -192 160 ) textures/common/trigger 0 0 0 1 1
( 192 -192 0 ) ( 192 -192 160 ) ( 192 192 0 ) textures/common/trigger 0 0 0 1 1
( -192 -192 0 ) ( -192 -192 160 ) ( 192 -192 0 ) textures/common/trigger 0 0 0 1 1
( -192 192 0 ) ( 192 192 0 ) ( -192 192 160 ) textures/common/trigger 0 0 0 1 1
( -192 -192 0 ) ( 192 -192 0 ) ( -192 192 0 ) textures/common/trigger 0 0 0 1 1
( -192 -192 160 ) ( -192 192 160 ) ( 192 -192 160 ) textures/common/trigger 0 0 0 1 1
}
}
{
"classname" "func_terrain_cutout"
{
( -256 -256 -32 ) ( -256 0 -32 ) ( -256 -256 64 ) textures/common/trigger 0 0 0 1 1
( 0 -256 -32 ) ( 0 -256 64 ) ( 0 0 -32 ) textures/common/trigger 0 0 0 1 1
( -256 -256 -32 ) ( -256 -256 64 ) ( 0 -256 -32 ) textures/common/trigger 0 0 0 1 1
( -256 0 -32 ) ( 0 0 -32 ) ( -256 0 64 ) textures/common/trigger 0 0 0 1 1
( -256 -256 -32 ) ( 0 -256 -32 ) ( -256 0 -32 ) textures/common/trigger 0 0 0 1 1
( -256 -256 64 ) ( -256 0 64 ) ( 0 -256 64 ) textures/common/trigger 0 0 0 1 1
}
}
{
"classname" "sky_camera"
"origin" "64 -32 16"
"scale" "16"
}
{
"classname" "info_player_deathmatch"
"origin" "384 384 32"
}
"#;

    let mut cutout_png = Vec::new();
    let mut cutout_img = GrayImage::from_pixel(8, 8, Luma([255u8]));
    cutout_img.put_pixel(7, 7, Luma([0u8]));
    cutout_img
        .write_to(&mut std::io::Cursor::new(&mut cutout_png), ImageFormat::Png)
        .expect("encode cutout png");

    let manifest = r#"
[pack]
name = "bunker_fjord"
version = 1

[world]
map = "bunker_fjord"
trenchbroom_map = "maps/bunker_fjord.map"

[world.bounds]
mode = "clip_wall"
inset = 128.0

[world.skybox_3d]
model = "models/bunker_fjord/vista.glb"
scale = 0.0625
clip_near = 1.0
clip_far = 12000.0

[world.skybox_3d.fog]
color = [0.5, 0.6, 0.7]
near = 300.0
far = 4000.0

[[world.water]]
name = "fjord_bay"
mins_xy = [256.0, -512.0]
maxs_xy = [896.0, 256.0]
water_z = 32.0
bottom_z = -64.0
shader = "textures/liquids_sd/siwa_water"
fog_color = [0.05, 0.22, 0.28]
fog_density = 0.003

[[world.tiles]]
origin_xy = [-1024.0, -1024.0]
tile_size = 2048.0
flat_height = 0.0
resolution = 9
min_z = -64.0
max_z = 256.0
cutout_mask = "terrain/tile_0_cutout.png"
"#;

    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    write_file(&pack_dir.join("maps/bunker_fjord.map"), map_text.as_bytes());
    write_file(&pack_dir.join("terrain/tile_0_cutout.png"), &cutout_png);
    write_file(
        &pack_dir.join("src/models/bunker_fjord/vista.glb"),
        &test_prop_with_col_glb("col_vista_ignored"),
    );

    validate_pack(&pack_dir).expect("validate pack");
    let report = build_pack(&pack_dir, &out_dir).expect("build pack");
    let files = read_pk3(&report.pk3);

    for required in [
        "maps/bunker_fjord.egw",
        "maps/bunker_fjord.egwsurf",
        "maps/bunker_fjord.egwsky",
        "maps/bunker_fjord/probes.epv1",
        "maps/bunker_fjord/tile_0.ehf",
        "maps/bunker_fjord/tile_0.ecm1",
        "models/bunker_fjord/vista.glb",
    ] {
        assert!(files.contains_key(required), "missing entry {required}");
    }
    assert!(!files.contains_key("terrain/tile_0_cutout.png"));

    let egw = EgwManifest::parse_with_sidecar(
        std::str::from_utf8(&files["maps/bunker_fjord.egw"]).expect("utf8 egw"),
        files.get("maps/bunker_fjord.egwbin").map(Vec::as_slice),
    )
    .expect("parse egw");

    assert_eq!(egw.collision_brushes.len(), 10);
    assert!(egw.inline_models.is_empty());
    assert_eq!(egw.portal_areas.len(), 1);
    assert_eq!(egw.portal_areas[0].area_id, 0);

    let ents = parse_entities(&egw.entity_string).expect("parse entities");
    let ws = ents
        .iter()
        .find(|e| e.classname() == Some("worldspawn"))
        .expect("worldspawn");
    assert_eq!(
        ws.get(crate::bounds::WORLDSPAWN_BOUNDS_MODE_KEY),
        Some("clip_wall")
    );
    assert_eq!(
        ws.get(crate::bounds::WORLDSPAWN_BOUNDS_MINS_KEY),
        Some("-896 -896")
    );
    assert_eq!(
        ws.get(crate::bounds::WORLDSPAWN_BOUNDS_MAXS_KEY),
        Some("896 896")
    );
    assert!(
        ws.get("waterfogvars")
            .is_some_and(|v| v.starts_with("0.003000 0.0500 0.2200 0.2800"))
    );

    let surf = EgwSurfaceTable::parse(
        std::str::from_utf8(&files["maps/bunker_fjord.egwsurf"]).expect("utf8 egwsurf"),
    )
    .expect("parse egwsurf");
    let water_face = surf
        .faces
        .iter()
        .find(|f| f.shader == "textures/liquids_sd/siwa_water")
        .expect("water face in egwsurf");
    assert_ne!(
        egw.collision_brushes[water_face.brush as usize].contents & CONTENTS_WATER,
        0
    );

    let sky = EgwSkybox3d::parse(
        std::str::from_utf8(&files["maps/bunker_fjord.egwsky"]).expect("utf8 egwsky"),
    )
    .expect("parse egwsky");
    assert_eq!(sky.model, "models/bunker_fjord/vista.glb");
    assert!((sky.scale - 0.0625).abs() < 1e-6);
    assert_eq!(sky.portal_origin, [64.0, -32.0, 16.0]);
    assert_eq!(sky.clip_near, Some(1.0));
    assert_eq!(sky.clip_far, Some(12_000.0));
    assert!(sky.fog.is_some());

    let pv = egw.probe_volume.as_ref().expect("probe_volume");
    assert_eq!(
        pv.probe_data_path.as_deref(),
        Some("maps/bunker_fjord/probes.epv1")
    );
    let probes =
        EgwProbeGrid::decode_epv1(&files["maps/bunker_fjord/probes.epv1"]).expect("decode EPV1");
    let indoor = probes.sample(Vec3::new(0.0, 0.0, 48.0));
    let outdoor = probes.sample(Vec3::new(400.0, 400.0, 48.0));
    assert!(indoor.sky_visibility < 0.2, "indoor={indoor:?}");
    assert!(outdoor.sky_visibility > 0.8, "outdoor={outdoor:?}");
    assert!(indoor.irradiance[0] > 0.3, "indoor light={indoor:?}");

    let cutout = EgwHeightfieldCutoutMask::decode_ecm1(&files["maps/bunker_fjord/tile_0.ecm1"])
        .expect("decode ECM1");
    assert!(cutout.is_cell_cutout(3, 3));
    assert!(cutout.is_cell_cutout(7, 7));
    assert!(!cutout.is_cell_cutout(0, 0));

    let tile_data = EgwHeightfieldTileData::decode_ehf(&files["maps/bunker_fjord/tile_0.ehf"])
        .expect("decode EHF1");
    let hf = EgwHeightfieldData::new(egw.tiles[0].clone(), tile_data)
        .with_ecm1_cutout(&files["maps/bunker_fjord/tile_0.ecm1"]);
    let world = EgwCollisionWorld::from_manifest(&egw, vec![hf]);

    let exit_trace = world.box_trace(
        Vec3::new(700.0, 0.0, 128.0),
        Vec3::new(1000.0, 0.0, 128.0),
        STAND_MINS,
        STAND_MAXS,
        0,
        MASK_PLAYERSOLID,
    );
    assert!(exit_trace.fraction < 1.0);

    assert_ne!(
        world.point_contents(Vec3::new(500.0, 0.0, 16.0), 0) & CONTENTS_WATER,
        0
    );
    assert_eq!(
        world.point_contents(Vec3::new(500.0, 0.0, 64.0), 0) & CONTENTS_WATER,
        0
    );

    let cutout_trace = world.box_trace(
        Vec3::new(-128.0, -128.0, 64.0),
        Vec3::new(-128.0, -128.0, -48.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert_eq!(cutout_trace.fraction, 1.0);

    let solid_trace = world.box_trace(
        Vec3::new(-800.0, -800.0, 64.0),
        Vec3::new(-800.0, -800.0, -48.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert!(solid_trace.fraction > 0.4 && solid_trace.fraction < 0.7);

    let first_pk3 = std::fs::read(&report.pk3).expect("read pk3");
    build_pack(&pack_dir, &out_dir).expect("rebuild pk3");
    assert_eq!(std::fs::read(&report.pk3).expect("reread pk3"), first_pk3);
}

#[test]
fn custom_vehicle_definitions_are_discovered_validated_and_packaged_deterministically() {
    let scratch = Scratch::new("custom_vehicles");
    let pack_dir = scratch.0.join("pack");
    let out_dir = scratch.0.join("dist");

    let jeep_toml = r#"
schema_version = 1
name = "willys_jeep"
display_name = "Willys MB Jeep"
class = "wheeled"

[hull]
mins = [-68.0, -34.0, 0.0]
maxs = [68.0, 34.0, 56.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
collision_boxes = [
    { mins = [-64.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0] },
]

[handling]
max_forward_speed = 540.0
max_reverse_speed = 180.0
acceleration = 380.0
brake_decel = 520.0
rolling_drag = 1.1
lateral_grip = 9.5
turn_rate_deg_per_sec = 92.0
max_steer_angle_deg = 38.0
wheel_radius = 14.0
step_height = 20.0
max_climb_deg = 34.0

[suspension]
probes = [[48.0, 28.0], [48.0, -28.0], [-48.0, 28.0], [-48.0, -28.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 12.0

[health]
max_health = 180
default_respawn_ms = 20000

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 14.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
pitch_min_deg = -45.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 58.0, 0.0]

[render]
model_lod0 = "models/vehicles/willys_jeep_lod0.glb"
model_lod1 = "models/vehicles/willys_jeep_lod1.glb"
hull_node = "hull"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]
"#;

    let map_text = r#"{
"classname" "worldspawn"
"message" "Jeep Valley"
}
{
"classname" "vehicle_spawn"
"origin" "128 0 16"
"vehicle_type" "willys_jeep"
"team" "allies"
}
{
"classname" "info_player_deathmatch"
"origin" "0 0 32"
}
"#;

    let manifest = r#"
[pack]
name = "jeep_valley"
version = 1

[world]
map = "jeep_valley"
trenchbroom_map = "maps/jeep_valley.map"
include_vehicles = true

[[world.vehicles]]
definition = "vehicles/willys_jeep.vehicle.toml"

[[world.tiles]]
origin_xy = [-1024.0, -1024.0]
tile_size = 2048.0
flat_height = 0.0
resolution = 3
"#;

    let jeep_glb = crate::vehicles::build_truck_glb(false).expect("build jeep proxy glb");
    let jeep_lod1_glb = crate::vehicles::build_truck_glb(true).expect("build jeep lod1 glb");

    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    write_file(&pack_dir.join("maps/jeep_valley.map"), map_text.as_bytes());
    write_file(
        &pack_dir.join("vehicles/willys_jeep.vehicle.toml"),
        jeep_toml.as_bytes(),
    );
    write_file(
        &pack_dir.join("src/models/vehicles/willys_jeep_lod0.glb"),
        &jeep_glb,
    );
    write_file(
        &pack_dir.join("src/models/vehicles/willys_jeep_lod1.glb"),
        &jeep_lod1_glb,
    );

    validate_pack(&pack_dir).expect("validate pack with custom vehicle");
    let report = build_pack(&pack_dir, &out_dir).expect("build pack with custom vehicle");
    let files = read_pk3(&report.pk3);

    for required in [
        "vehicles/willys_jeep.vehicle.toml",
        "vehicles/tank.vehicle.toml",
        "vehicles/transport_truck.vehicle.toml",
        "models/vehicles/willys_jeep_lod0.glb",
        "models/vehicles/willys_jeep_lod1.glb",
    ] {
        assert!(files.contains_key(required), "missing entry {required}");
    }

    let packaged_toml =
        std::str::from_utf8(&files["vehicles/willys_jeep.vehicle.toml"]).expect("utf8 toml");
    let parsed = etgold_physics::vehicle::VehicleDefinition::parse_toml(packaged_toml)
        .expect("packaged custom vehicle parses cleanly");
    assert_eq!(parsed.name, "willys_jeep");

    // Missing LOD0 model must fail validation.
    std::fs::remove_file(pack_dir.join("src/models/vehicles/willys_jeep_lod0.glb"))
        .expect("remove lod0");
    let err = validate_pack(&pack_dir).expect_err("missing vehicle model must fail");
    assert!(
        err.to_string().contains("willys_jeep_lod0.glb"),
        "unexpected error: {err}"
    );

    // Restore LOD0, then break collision_boxes out of hull envelope -> must fail validation.
    write_file(
        &pack_dir.join("src/models/vehicles/willys_jeep_lod0.glb"),
        &jeep_glb,
    );
    let bad_box_toml = jeep_toml.replace(
        "mins = [-64.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0]",
        "mins = [-400.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0]",
    );
    write_file(
        &pack_dir.join("vehicles/willys_jeep.vehicle.toml"),
        bad_box_toml.as_bytes(),
    );
    let box_err = validate_pack(&pack_dir).expect_err("oob collision box must fail");
    assert!(
        box_err.to_string().contains("collision_boxes"),
        "unexpected error: {box_err}"
    );
}

#[test]
fn propagates_material_orm_paths_surface_flags_and_tile_layer_overrides() {
    use etgold_physics::{
        SURF_GRASS, SURF_GRAVEL, SURF_LANDMINE, SURF_NOSTEPS, SURF_RUBBLE, SURF_SNOW, SURF_WOOD,
    };

    let scratch = Scratch::new("orm_surface_flags");
    let pack_dir = scratch.0.join("surface_valley");
    let out_dir = scratch.0.join("dist");

    let manifest = r#"
[pack]
name = "surface_valley"
version = 1

[world]
map = "surface_valley"

[[world.tiles]]
origin_xy = [-1024.0, -1024.0]
tile_size = 1024.0
flat_height = 0.0
resolution = 3
splat_path = "maps/surface_valley/splat_0.tga"
material_layers = ["terrain/grass", "terrain/gravel", "terrain/rock", "terrain/snow"]

[[world.tiles]]
origin_xy = [0.0, -1024.0]
tile_size = 1024.0
flat_height = 0.0
resolution = 3
surface_flags = "gravel"
splat_path = "maps/surface_valley/splat_1.tga"
material_layers = ["terrain/grass", "terrain/gravel", "terrain/rock", "terrain/snow"]
layer_surface_flags = ["wood", "none"]

[[world.materials]]
name = "terrain/grass"
fallback_path = "textures/temperate_sd/grass_path1"
orm_ktx2_path = "textures/terrain/grass_orm.ktx2"
orm_fallback_path = "textures/terrain/grass_orm.png"
surface_flags = "grass|landmine"

[[world.materials]]
name = "terrain/gravel"
fallback_path = "textures/temperate_sd/dirt3"
surface_flags = ["gravel", "nosteps"]

[[world.materials]]
name = "terrain/rock"
fallback_path = "textures/temperate_sd/rock_gray"
surface_flags = "rock"

[[world.materials]]
name = "terrain/snow"
fallback_path = "textures/snow_sd/snow_01"
surface_flags = 0x00400000
"#;

    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    write_file(
        &pack_dir.join("src/maps/surface_valley/splat_0.tga"),
        b"splat0",
    );
    write_file(
        &pack_dir.join("src/maps/surface_valley/splat_1.tga"),
        b"splat1",
    );
    write_file(
        &pack_dir.join("src/textures/terrain/grass_orm.ktx2"),
        b"ktx2-orm",
    );
    write_file(
        &pack_dir.join("src/textures/terrain/grass_orm.png"),
        b"png-orm",
    );

    validate_pack(&pack_dir).expect("validate pack with ORM and surface flags");
    let report = build_pack(&pack_dir, &out_dir).expect("build pack");
    let files = read_pk3(&report.pk3);
    let egw = EgwManifest::parse_with_sidecar(
        std::str::from_utf8(&files["maps/surface_valley.egw"]).expect("utf8 egw"),
        files.get("maps/surface_valley.egwbin").map(Vec::as_slice),
    )
    .expect("valid egw");

    assert_eq!(
        egw.materials[0].orm_ktx2_path.as_deref(),
        Some("textures/terrain/grass_orm.ktx2")
    );
    assert_eq!(
        egw.materials[0].orm_fallback_path.as_deref(),
        Some("textures/terrain/grass_orm.png")
    );
    assert_eq!(egw.materials[0].surface_flags, SURF_GRASS | SURF_LANDMINE);
    assert_eq!(egw.materials[1].surface_flags, SURF_GRAVEL | SURF_NOSTEPS);
    assert_eq!(egw.materials[2].surface_flags, SURF_RUBBLE);
    assert_eq!(egw.materials[3].surface_flags, SURF_SNOW);

    assert_eq!(
        egw.tiles[0].layer_surface_flags,
        vec![
            SURF_GRASS | SURF_LANDMINE,
            SURF_GRAVEL | SURF_NOSTEPS,
            SURF_RUBBLE,
            SURF_SNOW,
        ]
    );
    assert_eq!(egw.tiles[1].surface_flags, SURF_GRAVEL);
    assert_eq!(
        egw.tiles[1].layer_surface_flags,
        vec![SURF_WOOD, 0, SURF_RUBBLE, SURF_SNOW]
    );

    // Missing ORM asset must fail validation.
    std::fs::remove_file(pack_dir.join("src/textures/terrain/grass_orm.png"))
        .expect("remove orm fallback");
    let err = validate_pack(&pack_dir).expect_err("missing orm_fallback_path must fail");
    assert!(err.to_string().contains("grass_orm.png"), "{err}");

    // Unknown surface flag name must fail manifest parsing.
    write_file(
        &pack_dir.join("src/textures/terrain/grass_orm.png"),
        b"png-orm",
    );
    let bad_flag = manifest.replace("surface_flags = \"rock\"", "surface_flags = \"unobtanium\"");
    write_file(&pack_dir.join("pack.toml"), bad_flag.as_bytes());
    let err = validate_pack(&pack_dir).expect_err("unknown surface flag must fail");
    assert!(err.to_string().contains("unobtanium"), "{err}");
}

#[test]
fn validates_egw_objective_models_target_speakers_and_sps_scripts() {
    let scratch = Scratch::new("obj_audio_validate");
    let pack_dir = scratch.0.join("audio_obj");
    let out_dir = scratch.0.join("dist");

    let map_text = r#"
{
"classname" "worldspawn"
"message" "Audio Objective Test"
}
{
"classname" "egw_objective"
"objective_id" "radar_dish"
"origin" "128 0 0"
"kind" "destructible"
"team" "axis"
"model_built" "models/obj_built.glb"
"model_unbuilt" "models/mapobjects/sandbags/sandbags.md3"
"model_destroyed" "models/obj_wreck.glb"
}
{
"classname" "target_speaker"
"origin" "0 128 64"
"noise" "sound/custom/wind.wav"
"spawnflags" "1"
}
{
"classname" "target_speaker"
"origin" "0 256 64"
"noise" "sound/world/flag.wav"
"spawnflags" "1"
}
{
"classname" "target_speaker"
"origin" "0 384 64"
"noise" "*death1.wav"
}
{
"classname" "info_player_deathmatch"
"origin" "0 0 32"
}
"#;

    let sps_text = r#"speakerScript
{
    // Ambient river and custom wind loops.
    speakerDef {
        noise "sound/custom/wind.wav"
        origin 0 0 64
        looped "on"
        broadcast "global"
        volume 96
        range 1250
    }
    speakerDef {
        noise "sound/world/water_01.wav"
        origin 256 0 32
        looped "on"
        broadcast "nopvs"
        volume 140
        range 1600
    }
}
"#;

    let manifest = r#"
[pack]
name = "audio_obj"
version = 1

[world]
map = "audio_obj"
trenchbroom_map = "maps/audio_obj.map"
allow_stock_models = true
allow_stock_paths = ["sound/world/"]
"#;

    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    write_file(&pack_dir.join("maps/audio_obj.map"), map_text.as_bytes());
    write_file(
        &pack_dir.join("src/models/obj_built.glb"),
        &test_prop_with_col_glb("col_built"),
    );
    write_file(
        &pack_dir.join("src/models/obj_wreck.glb"),
        &test_prop_with_col_glb("col_wreck"),
    );
    write_file(&pack_dir.join("src/sound/custom/wind.wav"), b"RIFF....WAVE");
    write_file(
        &pack_dir.join("src/sound/maps/audio_obj.sps"),
        sps_text.as_bytes(),
    );

    validate_pack(&pack_dir).expect("valid objective models, speakers, and .sps should pass");
    build_pack(&pack_dir, &out_dir).expect("build valid pack");

    // 1. Missing egw_objective model_destroyed must fail.
    std::fs::remove_file(pack_dir.join("src/models/obj_wreck.glb")).expect("remove wreck");
    let err = validate_pack(&pack_dir).expect_err("missing objective model must fail");
    assert!(err.to_string().contains("models/obj_wreck.glb"), "{err}");
    write_file(
        &pack_dir.join("src/models/obj_wreck.glb"),
        &test_prop_with_col_glb("col_wreck"),
    );

    // 2. Disallowed stock egw_objective model_unbuilt must fail when allow_stock_models = false.
    let no_stock_models =
        manifest.replace("allow_stock_models = true", "allow_stock_models = false");
    write_file(&pack_dir.join("pack.toml"), no_stock_models.as_bytes());
    let err = validate_pack(&pack_dir).expect_err("disallowed stock objective model must fail");
    assert!(err.to_string().contains("sandbags.md3"), "{err}");
    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());

    // 3. Missing local target_speaker noise must fail.
    std::fs::remove_file(pack_dir.join("src/sound/custom/wind.wav")).expect("remove wind.wav");
    let err = validate_pack(&pack_dir).expect_err("missing target_speaker noise must fail");
    assert!(err.to_string().contains("sound/custom/wind.wav"), "{err}");
    write_file(&pack_dir.join("src/sound/custom/wind.wav"), b"RIFF....WAVE");

    // 4. Disallowed stock target_speaker noise must fail when allow_stock_paths omits sound/world/.
    let no_stock_sound = manifest.replace(
        "allow_stock_paths = [\"sound/world/\"]",
        "allow_stock_paths = []",
    );
    write_file(&pack_dir.join("pack.toml"), no_stock_sound.as_bytes());
    let err = validate_pack(&pack_dir).expect_err("disallowed stock speaker sound must fail");
    assert!(err.to_string().contains("sound/world/flag.wav"), "{err}");

    // 5. Missing .sps sound reference must fail even when target_speaker sounds are valid.
    let sps_missing = sps_text.replace("sound/world/water_01.wav", "sound/custom/missing.wav");
    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    write_file(
        &pack_dir.join("src/sound/maps/audio_obj.sps"),
        sps_missing.as_bytes(),
    );
    let err = validate_pack(&pack_dir).expect_err("missing .sps sound must fail");
    assert!(
        err.to_string().contains("sound/custom/missing.wav"),
        "{err}"
    );

    // 6. Malformed .sps script syntax must fail.
    write_file(
        &pack_dir.join("src/sound/maps/audio_obj.sps"),
        b"speakerScript { speakerDef { looped maybe } }",
    );
    let err = validate_pack(&pack_dir).expect_err("malformed .sps must fail");
    assert!(err.to_string().contains("audio_obj.sps"), "{err}");
}

#[test]
fn validates_carryable_models_requires_objectives_and_custom_vo() {
    let scratch = Scratch::new("carryable_validate");
    let pack_dir = scratch.0.join("heist_map");

    let map_text = r#"
{
"classname" "worldspawn"
"message" "Heist Validation Test"
"egw_defending_team" "axis"
"egw_win_objectives" "gold_delivery"
}
{
"classname" "egw_objective"
"objective_id" "vault_gate"
"origin" "0 0 0"
"kind" "destructible"
"team" "axis"
"vo_destroyed_allies" "sound/vo/gate_blown.wav"
"vo_destroyed_axis" "axis_hq_objective_lost"
}
{
"classname" "egw_carryable"
"objective_id" "gold_crate"
"carryable_id" "gold"
"team" "allies"
"origin" "200 0 0"
"model" "models/gold_crate.glb"
"requires_objectives" "vault_gate"
}
{
"classname" "egw_dropoff_zone"
"objective_id" "gold_delivery"
"carryable_id" "gold"
"team" "allies"
"count_target" "2"
"origin" "600 0 0"
"requires_objectives" "vault_gate"
}
{
"classname" "team_CTF_bluespawn"
"origin" "100 0 32"
"requires_objectives" "vault_gate"
}
{
"classname" "vehicle_spawn"
"vehicle_type" "tank"
"team" "allies"
"origin" "300 0 16"
"requires_objectives" "gold_delivery"
}
"#;

    let manifest = r#"
[pack]
name = "heist_map"
version = 1

[world]
map = "heist_map"
trenchbroom_map = "maps/heist_map.map"
"#;

    write_file(&pack_dir.join("pack.toml"), manifest.as_bytes());
    write_file(&pack_dir.join("maps/heist_map.map"), map_text.as_bytes());
    write_file(
        &pack_dir.join("src/models/gold_crate.glb"),
        &test_prop_with_col_glb("col_gold"),
    );
    write_file(
        &pack_dir.join("src/sound/vo/gate_blown.wav"),
        b"RIFF....WAVE",
    );

    validate_pack(&pack_dir).expect("valid heist map should pass validation");

    // 1. Missing egw_carryable model must fail.
    std::fs::remove_file(pack_dir.join("src/models/gold_crate.glb")).expect("remove gold glb");
    let err = validate_pack(&pack_dir).expect_err("missing carryable model must fail");
    assert!(err.to_string().contains("models/gold_crate.glb"), "{err}");
    write_file(
        &pack_dir.join("src/models/gold_crate.glb"),
        &test_prop_with_col_glb("col_gold"),
    );

    // 2. Unknown requires_objectives reference must fail.
    let bad_req = map_text.replace(
        "\"requires_objectives\" \"vault_gate\"",
        "\"requires_objectives\" \"nonexistent_stage\"",
    );
    write_file(&pack_dir.join("maps/heist_map.map"), bad_req.as_bytes());
    let err = validate_pack(&pack_dir).expect_err("unknown requires_objectives must fail");
    assert!(err.to_string().contains("nonexistent_stage"), "{err}");

    // 3. Self-referencing requires_objectives must fail.
    let self_req = map_text.replace(
        "\"origin\" \"600 0 0\"\n\"requires_objectives\" \"vault_gate\"",
        "\"origin\" \"600 0 0\"\n\"requires_objectives\" \"gold_delivery\"",
    );
    write_file(&pack_dir.join("maps/heist_map.map"), self_req.as_bytes());
    let err = validate_pack(&pack_dir).expect_err("self-referencing requires_objectives must fail");
    assert!(err.to_string().contains("cannot reference itself"), "{err}");

    // 4. Missing custom VO .wav path must fail.
    write_file(&pack_dir.join("maps/heist_map.map"), map_text.as_bytes());
    std::fs::remove_file(pack_dir.join("src/sound/vo/gate_blown.wav")).expect("remove vo wav");
    let err = validate_pack(&pack_dir).expect_err("missing custom VO wav must fail");
    assert!(err.to_string().contains("sound/vo/gate_blown.wav"), "{err}");
}
