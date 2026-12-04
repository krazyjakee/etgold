use etgold_models::{GlbLimits, GlbScene};
use glam::{DVec3, Vec3};

use super::map_parser::compute_brush_bounds;
use super::terrain_glb::MAX_PREVIEW_DIM;
use super::*;

const SYNTHETIC_MAP: &str = r#"
// Game: ETGold
// Format: Quake3
{
"classname" "worldspawn"
"message" "Tank Arena"
// brush 0: 64x64x64 convex collision hull at (0..64, 0..64, 0..64)
{
( 0 0 0 ) ( 0 64 0 ) ( 0 0 64 ) col_concrete 0 0 0 1 1 0 0 0
( 64 0 0 ) ( 64 0 64 ) ( 64 64 0 ) col_concrete 0 0 0 1 1 0 0 0
( 0 0 0 ) ( 0 0 64 ) ( 64 0 0 ) col_concrete 0 0 0 1 1 0 0 0
( 0 64 0 ) ( 64 64 0 ) ( 0 64 64 ) col_concrete 0 0 0 1 1 0 0 0
( 0 0 0 ) ( 64 0 0 ) ( 0 64 0 ) col_concrete 0 0 0 1 1 0 0 0
( 0 0 64 ) ( 0 64 64 ) ( 64 0 64 ) col_concrete 0 0 0 1 1 0 0 0
}
// patch 0: should be skipped gracefully
{
patchDef2
{
textures/common/caulk
( 3 3 0 0 0 )
(
( ( 0 0 0 0 0 ) ( 0 32 0 0 1 ) ( 0 64 0 0 2 ) )
( ( 32 0 0 1 0 ) ( 32 32 16 1 1 ) ( 32 64 0 1 2 ) )
( ( 64 0 0 2 0 ) ( 64 32 0 2 1 ) ( 64 64 0 2 2 ) )
)
}
}
}
// entity 1: inline brush func_door
{
"classname" "func_door"
"angle" "90"
{
( 100 200 0 ) ( 100 216 0 ) ( 100 200 96 ) stone/door 0 0 0 1 1
( 228 200 0 ) ( 228 200 96 ) ( 228 216 0 ) stone/door 0 0 0 1 1
( 100 200 0 ) ( 100 200 96 ) ( 228 200 0 ) stone/door 0 0 0 1 1
( 100 216 0 ) ( 228 216 0 ) ( 100 216 96 ) stone/door 0 0 0 1 1
( 100 200 0 ) ( 228 200 0 ) ( 100 216 0 ) stone/door 0 0 0 1 1
( 100 200 96 ) ( 100 216 96 ) ( 228 200 96 ) stone/door 0 0 0 1 1
}
}
// entity 2: point entity
{
"classname" "vehicle_spawn"
"vehicle_type" "tank"
"team" "axis"
"origin" "-4096 0 64"
}
"#;

#[test]
fn parses_synthetic_map_with_collision_hull_and_inline_door() {
    let entities = parse_trenchbroom_map(SYNTHETIC_MAP).expect("parse map");
    assert_eq!(entities.len(), 3);

    let world = &entities[0];
    assert_eq!(
        world.properties.get("classname").map(String::as_str),
        Some("worldspawn")
    );
    assert_eq!(
        world.properties.get("message").map(String::as_str),
        Some("Tank Arena")
    );
    assert_eq!(world.brushes.len(), 1);
    let hull = &world.brushes[0];
    assert!(hull.is_collision_hull);
    assert_eq!(hull.planes.len(), 6);
    assert!((hull.mins - Vec3::ZERO).length() < 1e-4, "{:?}", hull.mins);
    assert!(
        (hull.maxs - Vec3::splat(64.0)).length() < 1e-4,
        "{:?}",
        hull.maxs
    );

    let door = &entities[1];
    assert_eq!(
        door.properties.get("classname").map(String::as_str),
        Some("func_door")
    );
    assert_eq!(door.brushes.len(), 1);
    let door_brush = &door.brushes[0];
    assert!(!door_brush.is_collision_hull);
    assert!(
        (door_brush.mins - Vec3::new(100.0, 200.0, 0.0)).length() < 1e-4,
        "{:?}",
        door_brush.mins
    );
    assert!(
        (door_brush.maxs - Vec3::new(228.0, 216.0, 96.0)).length() < 1e-4,
        "{:?}",
        door_brush.maxs
    );

    let vehicle = &entities[2];
    assert_eq!(
        vehicle.properties.get("classname").map(String::as_str),
        Some("vehicle_spawn")
    );
    assert_eq!(
        vehicle.properties.get("vehicle_type").map(String::as_str),
        Some("tank")
    );
    assert!(vehicle.brushes.is_empty());
}

#[test]
fn brush_faces_keep_quake3_and_valve220_texture_projections() {
    let map = r#"
{
"classname" "worldspawn"
{
( -32 -32 -16 ) ( -32 32 -16 ) ( -32 -32 16 ) textures/town_wall/town_c38a 16 8 0 0.5 0.5 0 0 0
( 32 -32 -16 ) ( 32 -32 16 ) ( 32 32 -16 ) textures/town_wall/town_c38a 0 0 90 0.5 0.5
( -32 -32 -16 ) ( -32 -32 16 ) ( 32 -32 -16 ) textures/town_wall/town_c38a [ 1 0 0 4 ] [ 0 0 -1 2 ] 0 0.5 0.5
( -32 32 -16 ) ( 32 32 -16 ) ( -32 32 16 ) common/caulk 0 0 0 1 1
( -32 -32 -16 ) ( 32 -32 -16 ) ( -32 32 -16 ) common/caulk 0 0 0 1 1
( -32 -32 16 ) ( -32 32 16 ) ( 32 -32 16 ) textures/town_floor/floor_d01 0 0 0 0.5 0.5
}
}
"#;
    let entities = parse_trenchbroom_map(map).expect("parse");
    let planes = &entities[0].brushes[0].planes;
    // -X wall: Q3 base axes (y, -z) at scale 0.5 with a (16, 8) texel shift.
    let west = planes[0].tex.expect("west projection");
    assert_eq!(west.s, [0.0, 2.0, 0.0, 16.0]);
    assert_eq!(west.t, [0.0, 0.0, -2.0, 8.0]);
    // +X wall rotated 90 degrees: s follows -z, t follows -y.
    let east = planes[1].tex.expect("east projection");
    assert!(
        (Vec3::new(east.s[0], east.s[1], east.s[2]) - Vec3::new(0.0, 0.0, 2.0)).length() < 1e-5
    );
    assert!(
        (Vec3::new(east.t[0], east.t[1], east.t[2]) - Vec3::new(0.0, 2.0, 0.0)).length() < 1e-5
    );
    // Valve 220 axes divided by their scale, offsets kept.
    let south = planes[2].tex.expect("valve projection");
    assert_eq!(south.s, [2.0, 0.0, 0.0, 4.0]);
    assert_eq!(south.t, [0.0, 0.0, -2.0, 2.0]);
    // Floor / ceiling faces project from above.
    let top = planes[5].tex.expect("top projection");
    assert_eq!(top.s, [2.0, 0.0, 0.0, 0.0]);
    assert_eq!(top.t, [0.0, -2.0, 0.0, 0.0]);
}

#[test]
fn parses_valve220_format_and_textures_common_col_shader() {
    let map = r#"
{
"classname" "worldspawn"
{
( -32 -32 -16 ) ( -32 32 -16 ) ( -32 -32 16 ) textures/common/col_metal [ 0 1 0 0 ] [ 0 0 -1 0 ] 0 1 1
( 32 -32 -16 ) ( 32 -32 16 ) ( 32 32 -16 ) common/caulk [ 0 1 0 0 ] [ 0 0 -1 0 ] 0 1 1
( -32 -32 -16 ) ( -32 -32 16 ) ( 32 -32 -16 ) common/caulk [ 1 0 0 0 ] [ 0 0 -1 0 ] 0 1 1
( -32 32 -16 ) ( 32 32 -16 ) ( -32 32 16 ) common/caulk [ 1 0 0 0 ] [ 0 0 -1 0 ] 0 1 1
( -32 -32 -16 ) ( 32 -32 -16 ) ( -32 32 -16 ) common/caulk [ 1 0 0 0 ] [ 0 -1 0 0 ] 0 1 1
( -32 -32 16 ) ( -32 32 16 ) ( 32 -32 16 ) common/caulk [ 1 0 0 0 ] [ 0 -1 0 0 ] 0 1 1
}
}
"#;
    let entities = parse_trenchbroom_map(map).expect("valve220 parse");
    assert_eq!(entities.len(), 1);
    let brush = &entities[0].brushes[0];
    assert!(brush.is_collision_hull);
    assert!((brush.mins - Vec3::new(-32.0, -32.0, -16.0)).length() < 1e-4);
    assert!((brush.maxs - Vec3::new(32.0, 32.0, 16.0)).length() < 1e-4);
}

#[test]
fn rejects_malformed_brushes_and_plane_limits() {
    let too_few =
        r#"{ "classname" "worldspawn" { ( 0 0 0 ) ( 0 64 0 ) ( 0 0 64 ) col_a 0 0 0 1 1 } }"#;
    assert!(parse_trenchbroom_map(too_few).is_err());

    let mut too_many = String::from("{ \"classname\" \"worldspawn\" {\n");
    for _ in 0..=MAX_PLANES_PER_BRUSH {
        too_many.push_str("( 0 0 0 ) ( 0 64 0 ) ( 0 0 64 ) col_a 0 0 0 1 1\n");
    }
    too_many.push_str("} }");
    assert!(parse_trenchbroom_map(&too_many).is_err());

    assert!(parse_trenchbroom_map("{ \"classname\" \"worldspawn\"").is_err());
}

#[test]
fn compute_brush_bounds_handles_many_plane_prism_and_empty_volume() {
    // 32-sided regular prism of apothem 100 in XY, Z in [-32, 96].
    let sides = 32usize;
    let r = 100.0f64;
    let mut planes = Vec::with_capacity(sides + 2);
    planes.push((DVec3::NEG_Z, 32.0));
    planes.push((DVec3::Z, 96.0));
    for k in 0..sides {
        let angle = (k as f64) * std::f64::consts::TAU / (sides as f64);
        planes.push((DVec3::new(angle.cos(), angle.sin(), 0.0), r));
    }
    let (mins, maxs) = compute_brush_bounds(&planes).expect("32-sided prism bounds");
    let circum = (r / (std::f64::consts::PI / (sides as f64)).cos()) as f32;
    assert!((mins.x + r as f32).abs() < 1e-2, "{mins:?}");
    assert!((maxs.x - r as f32).abs() < 1e-2, "{maxs:?}");
    assert!((mins.y + r as f32).abs() < 1e-2, "{mins:?}");
    assert!((maxs.y - r as f32).abs() < 1e-2, "{maxs:?}");
    assert!((mins.z + 32.0).abs() < 1e-3, "{mins:?}");
    assert!((maxs.z - 96.0).abs() < 1e-3, "{maxs:?}");
    assert!(maxs.x <= circum + 1e-2);

    // Inverted planes (x <= 0 and x >= 10) yield no convex volume.
    let empty = [
        (DVec3::X, 0.0),
        (DVec3::NEG_X, -10.0),
        (DVec3::Y, 10.0),
        (DVec3::NEG_Y, 10.0),
        (DVec3::Z, 10.0),
        (DVec3::NEG_Z, 10.0),
    ];
    assert!(compute_brush_bounds(&empty).is_err());
}

#[test]
fn terrain_preview_glb_roundtrips_through_glb_scene() {
    let width = 17u32;
    let height = 17u32;
    let mut samples = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let nx = (x as f32 / (width - 1) as f32) * 2.0 - 1.0;
            let ny = (y as f32 / (height - 1) as f32) * 2.0 - 1.0;
            let bowl = ((nx * nx + ny * ny) * 0.5).clamp(0.0, 1.0);
            samples.push((bowl * 65535.0).round() as u16);
        }
    }
    samples[0] = 0;
    if let Some(last) = samples.last_mut() {
        *last = u16::MAX;
    }

    let glb = build_terrain_preview_glb(
        width,
        height,
        -128.0,
        384.0,
        &samples,
        [-16384.0, -16384.0],
        32768.0,
    )
    .expect("build glb");

    assert_eq!(&glb[0..4], b"glTF");
    assert_eq!(u32::from_le_bytes([glb[4], glb[5], glb[6], glb[7]]), 2);
    assert!(glb.len().is_multiple_of(4));

    let mut scene = GlbScene::from_bytes(&glb, &GlbLimits::default()).expect("roundtrip GlbScene");
    assert_eq!(scene.primitives.len(), 1);
    let prim = &scene.primitives[0];
    assert_eq!(prim.positions.len(), (width * height) as usize);
    assert_eq!(
        prim.indices.len(),
        ((width - 1) * (height - 1) * 6) as usize
    );

    let (lo, hi) = scene.bounds().expect("bounds");
    assert!((lo - Vec3::new(-16384.0, -128.0, -16384.0)).length() < 1e-2);
    assert!((hi - Vec3::new(16384.0, 384.0, 16384.0)).length() < 1e-2);

    scene.convert_to_id_tech_axes();
    let (id_lo, id_hi) = scene.bounds().expect("id bounds");
    assert!((id_lo - Vec3::new(-16384.0, -16384.0, -128.0)).length() < 1e-2);
    assert!((id_hi - Vec3::new(16384.0, 16384.0, 384.0)).length() < 1e-2);
}

#[test]
fn terrain_preview_glb_decimates_large_grids_and_validates_inputs() {
    let large = vec![32768u16; 257 * 257];
    let glb = build_terrain_preview_glb(257, 257, 0.0, 512.0, &large, [-4096.0, -4096.0], 8192.0)
        .expect("decimated glb");
    let scene = GlbScene::from_bytes(&glb, &GlbLimits::default()).expect("decimated GlbScene");
    assert_eq!(
        scene.primitives[0].positions.len(),
        (MAX_PREVIEW_DIM * MAX_PREVIEW_DIM) as usize
    );

    assert!(build_terrain_preview_glb(1, 4, 0.0, 10.0, &[0; 4], [0.0, 0.0], 64.0).is_err());
    assert!(build_terrain_preview_glb(4, 4, 0.0, 10.0, &[0; 3], [0.0, 0.0], 64.0).is_err());
    assert!(build_terrain_preview_glb(4, 4, 10.0, 0.0, &[0; 16], [0.0, 0.0], 64.0).is_err());
    assert!(build_terrain_preview_glb(4, 4, 0.0, 10.0, &[0; 16], [0.0, 0.0], 0.0).is_err());
}

#[test]
fn multi_tile_terrain_preview_glb_covers_full_2x2_world_footprint() {
    let low = vec![0u16; 17 * 17];
    let high = vec![u16::MAX; 17 * 17];
    let tiles = [
        TerrainPreviewTile {
            width: 17,
            height: 17,
            min_z: -64.0,
            max_z: 256.0,
            samples: &low,
            origin_xy: [-2048.0, -2048.0],
            tile_size: 2048.0,
        },
        TerrainPreviewTile {
            width: 17,
            height: 17,
            min_z: -64.0,
            max_z: 256.0,
            samples: &low,
            origin_xy: [0.0, -2048.0],
            tile_size: 2048.0,
        },
        TerrainPreviewTile {
            width: 17,
            height: 17,
            min_z: -64.0,
            max_z: 256.0,
            samples: &high,
            origin_xy: [-2048.0, 0.0],
            tile_size: 2048.0,
        },
        TerrainPreviewTile {
            width: 17,
            height: 17,
            min_z: -64.0,
            max_z: 256.0,
            samples: &high,
            origin_xy: [0.0, 0.0],
            tile_size: 2048.0,
        },
    ];

    let glb = build_multi_tile_terrain_preview_glb(&tiles, 9).expect("2x2 preview glb");
    let mut scene = GlbScene::from_bytes(&glb, &GlbLimits::default()).expect("parse preview");
    assert_eq!(scene.primitives.len(), 1);
    assert_eq!(scene.primitives[0].positions.len(), 4 * 9 * 9);
    assert_eq!(scene.primitives[0].indices.len(), 4 * 8 * 8 * 6);

    scene.convert_to_id_tech_axes();
    let (id_lo, id_hi) = scene.bounds().expect("id bounds");
    assert!((id_lo - Vec3::new(-2048.0, -2048.0, -64.0)).length() < 1e-2);
    assert!((id_hi - Vec3::new(2048.0, 2048.0, 256.0)).length() < 1e-2);

    assert!(build_multi_tile_terrain_preview_glb(&[], 9).is_err());
    assert!(build_multi_tile_terrain_preview_glb(&tiles, 1).is_err());
}
