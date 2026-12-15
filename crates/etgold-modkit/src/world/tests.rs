use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use etgold_bsp::{EgwHeightfieldTileData, EgwInstance, EgwSunLight, EgwSurfaceTable};
use etgold_models::{GlbLimits, GlbScene};
use etgold_physics::{
    CONTENTS_SOLID, EgwCollisionWorld, EgwHeightfieldData, PmoveConfig, PmoveInput,
    PmovePlayerState, VehicleMoveInput, VehicleMoveState, VehicleType, VmoveConfig, pmove, vmove,
};
use glam::Vec3;

use super::{HeightfieldTileInput, WorldCompileInput, build_builtin_world, compile_world};

fn push_axis_box_brush(out: &mut String, mins: [f32; 3], maxs: [f32; 3], shader: &str) {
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

#[test]
fn builtin_world_dirs_compile_to_a_named_pk3_and_others_are_left_to_packs() {
    let out = std::env::temp_dir().join(format!(
        "etgold-modkit-builtin-world-{}",
        std::process::id()
    ));
    let report = build_builtin_world(Path::new("maps/ironvalley"), &out)
        .expect("ironvalley is built in")
        .expect("compiles");
    assert_eq!(report.pk3, out.join("ironvalley.pk3"));
    assert!(report.pk3.is_file());
    assert!(report.entries.iter().any(|e| e == "maps/ironvalley.egw"));
    assert!(
        report
            .entries
            .iter()
            .any(|e| e == "scripts/ironvalley.arena")
    );
    assert!(
        report
            .entries
            .iter()
            .any(|e| e == "models/vehicles/tank_lod0.glb")
    );
    assert!(build_builtin_world(Path::new("maps/tank_arena"), &out).is_none());
    assert!(build_builtin_world(Path::new("mods/xmas"), &out).is_none());
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn compiled_world_validates_and_matches_server_client_pmove_and_vmove_parity() {
    const RES: u32 = 33;
    const HALF: f32 = 4_096.0;
    const TILE_SIZE: f32 = HALF * 2.0;
    const MIN_Z: f32 = -64.0;
    const MAX_Z: f32 = 256.0;

    let mut samples = Vec::with_capacity((RES * RES) as usize);
    for iy in 0..RES {
        let v = iy as f32 / (RES - 1) as f32;
        let wy = -HALF + v * TILE_SIZE;
        for ix in 0..RES {
            let u = ix as f32 / (RES - 1) as f32;
            let wx = -HALF + u * TILE_SIZE;
            let z = if wx > 0.0 {
                ((wx / HALF) * 96.0 + (wy / HALF).abs() * 32.0).clamp(MIN_Z, MAX_Z)
            } else {
                0.0
            };
            let norm = ((z - MIN_Z) / (MAX_Z - MIN_Z)).clamp(0.0, 1.0);
            samples.push((norm * f32::from(u16::MAX)).round() as u16);
        }
    }

    let mut map_source =
        String::from("{\n\"classname\" \"worldspawn\"\n\"message\" \"Parity Test\"\n");
    push_axis_box_brush(
        &mut map_source,
        [-512.0, 512.0, -32.0],
        [512.0, 640.0, 128.0],
        "textures/common/col_concrete",
    );
    map_source.push_str("}\n");

    let input = WorldCompileInput {
        name: "parity_test".to_owned(),
        trenchbroom_map: Some(map_source),
        heightfields: vec![HeightfieldTileInput {
            origin_xy: [-HALF, -HALF],
            tile_size: TILE_SIZE,
            min_z: MIN_Z,
            max_z: MAX_Z,
            resolution: RES,
            samples,
            surface_flags: 0,
            splat_path: None,
            material_layers: Vec::new(),
        }],
        instances: Vec::new(),
        sun: EgwSunLight::default(),
        command_map: None,
        materials: Vec::new(),
        grass_mask_path: None,
        grass_layers: Vec::new(),
        generate_preview_glb: true,
        model_sources: BTreeMap::new(),
        model_search_dirs: Vec::new(),
    };

    let compiled = compile_world(&input).expect("compile parity test world");
    assert_eq!(compiled.manifest.name, "parity_test");
    assert_eq!(compiled.manifest.tiles.len(), 1);
    assert_eq!(compiled.manifest.collision_brushes.len(), 1);
    assert!(!compiled.manifest.exceeds_recommended_bounds());

    // Preview GLB must be a valid glTF 2.0 binary with POSITION min/max.
    let preview = compiled.preview_glb.as_ref().expect("preview GLB");
    let glb_scene =
        GlbScene::from_bytes(preview, &GlbLimits::default()).expect("valid preview GLB");
    assert!(!glb_scene.primitives.is_empty());

    // Decode EHF1 tile and build two independent EgwCollisionWorld instances (server + client).
    let tile_meta = compiled.manifest.tiles[0].clone();
    let tile_data =
        EgwHeightfieldTileData::decode_ehf(&compiled.heightfield_files[0].1).expect("decode EHF1");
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

    // Server authority and client prediction must stay bit-identical on compiled EGW terrain.
    let mut server_ps = PmovePlayerState {
        origin: Vec3::new(-1_024.0, 0.0, 48.0),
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

    assert_eq!(server_ps.origin, client_ps.origin);
    assert_eq!(server_ps.velocity, client_ps.velocity);
    assert!(
        server_ps.origin.x > -900.0,
        "player should walk forward across terrain, got {:?}",
        server_ps.origin
    );
    assert!(
        server_ps.origin.z > 10.0 && server_ps.origin.z < 64.0,
        "player should stand on ground, got z={}",
        server_ps.origin.z
    );

    let mut server_tank =
        VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(-1_024.0, -512.0, 24.0), 0.0, 0);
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
    assert!(
        server_tank.origin.x > -900.0 && server_tank.velocity.x > 100.0,
        "tank should drive forward across terrain, got {:?} / {:?}",
        server_tank.origin,
        server_tank.velocity
    );
}

fn build_territory_test_map(extra_entities: &str, include_allies_hq: bool) -> String {
    let mut out = String::new();
    out.push_str("{\n\"classname\" \"worldspawn\"\n\"message\" \"Territory Test\"\n}\n");

    out.push_str(
        "{\n\"classname\" \"territory_region\"\n\"region_id\" \"axis_hq\"\n\
         \"region_name\" \"Axis Depot\"\n\"is_hq_team\" \"axis\"\n",
    );
    push_axis_box_brush(
        &mut out,
        [-4096.0, -1024.0, -64.0],
        [-2048.0, 1024.0, 512.0],
        "textures/common/trigger",
    );
    out.push_str("}\n");

    out.push_str(
        "{\n\"classname\" \"territory_region\"\n\"region_id\" \"bridge\"\n\
         \"region_name\" \"River Bridge\"\n",
    );
    push_axis_box_brush(
        &mut out,
        [-1024.0, -1024.0, -64.0],
        [1024.0, 1024.0, 512.0],
        "textures/common/trigger",
    );
    out.push_str("}\n");

    out.push_str(
        "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"bridge\"\n\
         \"point_name\" \"A\"\n",
    );
    push_axis_box_brush(
        &mut out,
        [-256.0, -256.0, 0.0],
        [256.0, 256.0, 192.0],
        "textures/common/trigger",
    );
    out.push_str("}\n");

    out.push_str(
        "{\n\"classname\" \"territory_region\"\n\"region_id\" \"allies_hq\"\n\
         \"region_name\" \"Allied Airfield\"\n",
    );
    push_axis_box_brush(
        &mut out,
        [2048.0, -1024.0, -64.0],
        [4096.0, 1024.0, 512.0],
        "textures/common/trigger",
    );
    out.push_str("}\n");

    if include_allies_hq {
        out.push_str(
            "{\n\"classname\" \"team_hq\"\n\"team\" \"allies\"\n\
             \"region_id\" \"allies_hq\"\n\"origin\" \"3072 0 64\"\n}\n",
        );
    }

    out.push_str(
        "{\n\"classname\" \"territory_link\"\n\"from_region\" \"axis_hq\"\n\
         \"to_region\" \"bridge\"\n}\n",
    );
    out.push_str(
        "{\n\"classname\" \"territory_link\"\n\"from_region\" \"bridge\"\n\
         \"to_region\" \"axis_hq\"\n}\n",
    );
    out.push_str(
        "{\n\"classname\" \"territory_link\"\n\"from_region\" \"bridge\"\n\
         \"to_region\" \"allies_hq\"\n}\n",
    );

    out.push_str(extra_entities);
    out
}

fn territory_compile_input(map_text: String) -> WorldCompileInput {
    WorldCompileInput {
        name: "territory_test".to_owned(),
        trenchbroom_map: Some(map_text),
        heightfields: Vec::new(),
        instances: Vec::new(),
        sun: EgwSunLight::default(),
        command_map: None,
        materials: Vec::new(),
        grass_mask_path: None,
        grass_layers: Vec::new(),
        generate_preview_glb: false,
        model_sources: BTreeMap::new(),
        model_search_dirs: Vec::new(),
    }
}

#[test]
fn river_slick_flag_does_not_leak_to_other_faces() {
    let mut map = String::from("{\n\"classname\" \"worldspawn\"\n");
    push_axis_box_brush(&mut map, [-64., -64., -32.], [64., 64., 0.], "ice");
    map.push_str("}\n");
    let map = map.replace(
        "( 64 -64 0 ) ice 0 0 0 1 1",
        "( 64 -64 0 ) ice 0 0 0 1 1 0 2 0",
    );
    let compiled = compile_world(&territory_compile_input(map)).unwrap();
    let planes = &compiled.manifest.collision_brushes[0].planes;
    for plane in planes {
        assert_eq!(
            plane.surface_flags & etgold_physics::SURF_SLICK != 0,
            plane.normal[2] > 0.99
        );
    }
}

#[test]
fn textured_world_brushes_emit_a_surface_companion() {
    let map = r#"
{
"classname" "worldspawn"
{
( -32 -32 0 ) ( -32 32 0 ) ( -32 -32 64 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( 32 -32 0 ) ( 32 -32 64 ) ( 32 32 0 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -32 -32 0 ) ( -32 -32 64 ) ( 32 -32 0 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -32 32 0 ) ( 32 32 0 ) ( -32 32 64 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -32 -32 0 ) ( 32 -32 0 ) ( -32 32 0 ) textures/common/caulk 0 0 0 1 1
( -32 -32 64 ) ( -32 32 64 ) ( 32 -32 64 ) textures/town_roof/roof_c02 0 0 0 0.5 0.5
}
{
( 100 -16 0 ) ( 100 16 0 ) ( 100 -16 32 ) textures/common/col_concrete 0 0 0 1 1
( 132 -16 0 ) ( 132 -16 32 ) ( 132 16 0 ) textures/common/col_concrete 0 0 0 1 1
( 100 -16 0 ) ( 100 -16 32 ) ( 132 -16 0 ) textures/common/col_concrete 0 0 0 1 1
( 100 16 0 ) ( 132 16 0 ) ( 100 16 32 ) textures/common/col_concrete 0 0 0 1 1
( 100 -16 0 ) ( 132 -16 0 ) ( 100 16 0 ) textures/common/col_concrete 0 0 0 1 1
( 100 -16 32 ) ( 100 16 32 ) ( 132 -16 32 ) textures/common/col_concrete 0 0 0 1 1
}
"sky" "textures/skies/sd_batterysky"
}
"#;
    let compiled = compile_world(&territory_compile_input(map.to_owned())).expect("compile");
    let (path, bytes) = compiled
        .extra_files
        .iter()
        .find(|(p, _)| p.ends_with(".egwsurf"))
        .expect("surface companion");
    assert_eq!(path, "maps/territory_test.egwsurf");
    let table = EgwSurfaceTable::parse(std::str::from_utf8(bytes).expect("utf8")).expect("parse");
    assert_eq!(table.faces.len(), 5);
    assert!(table.faces.iter().all(|f| f.brush == 0 && f.plane != 4));
    assert_eq!(table.faces_for(&compiled.manifest).count(), 5);
    assert!(compiled.manifest.entity_string.contains("sd_batterysky"));
}

#[test]
fn dense_brush_surfaces_fit_without_losing_texture_projections() {
    // Exceed the companion cap even with single-line arrays, as on Norddal.
    const BRUSHES: usize = 80 * 80;
    let mut map = String::from("{\n\"classname\" \"worldspawn\"\n");
    for i in 0..BRUSHES {
        let x = (i % 80) as f32 * 8.;
        let y = (i / 80) as f32 * 8.;
        push_axis_box_brush(
            &mut map,
            [x, y, 0.],
            [x + 4., y + 4., 16.],
            "textures/norddal/timber",
        );
    }
    map.push_str("}\n");
    let compiled = compile_world(&territory_compile_input(map)).unwrap();
    let (_, bytes) = compiled
        .extra_files
        .iter()
        .find(|(p, _)| p.ends_with(".egwsurf"))
        .unwrap();
    let table = EgwSurfaceTable::parse(std::str::from_utf8(bytes).unwrap()).unwrap();
    assert!(toml::to_string(&table).unwrap().len() > etgold_bsp::MAX_EGW_SURFACE_BYTES);
    assert_eq!(table.faces_for(&compiled.manifest).count(), BRUSHES * 6);
    assert_eq!(table.faces[0].s, [0., 1., 0., 0.]);
    assert_eq!(table.faces[0].t, [0., 0., -1., 0.]);
}

#[test]
fn compiles_territory_entities_into_validated_egw_manifest() {
    let map_text = build_territory_test_map("", true);
    let compiled = compile_world(&territory_compile_input(map_text))
        .expect("valid territory map should compile");

    assert_eq!(compiled.manifest.territories.len(), 3);
    assert_eq!(compiled.manifest.territories[0].id, "axis_hq");
    assert_eq!(compiled.manifest.territories[0].name, "Axis Depot");
    assert_eq!(
        compiled.manifest.territories[0].is_hq_team.as_deref(),
        Some("axis")
    );
    assert_eq!(compiled.manifest.territories[1].id, "bridge");
    assert_eq!(compiled.manifest.territories[1].is_hq_team, None);
    assert_eq!(compiled.manifest.territories[2].id, "allies_hq");
    assert_eq!(
        compiled.manifest.territories[2].is_hq_team.as_deref(),
        Some("allies")
    );

    assert_eq!(
        compiled.manifest.territory_links,
        vec![
            ("axis_hq".to_owned(), "bridge".to_owned()),
            ("bridge".to_owned(), "allies_hq".to_owned()),
        ]
    );
    assert!(compiled.manifest.inline_models.is_empty());
    assert!(
        compiled
            .manifest
            .entity_string
            .contains("\"classname\" \"territory_capture_point\"")
    );
    assert!(
        compiled
            .manifest
            .entity_string
            .contains("\"origin\" \"0 0 96\"")
    );
}

#[test]
fn rejects_invalid_territory_links_missing_hq_and_unknown_refs() {
    let bad_link = build_territory_test_map(
        "{\n\"classname\" \"territory_link\"\n\"from_region\" \"bridge\"\n\
         \"to_region\" \"ghost_sector\"\n}\n",
        true,
    );
    let err = compile_world(&territory_compile_input(bad_link))
        .expect_err("unknown link target must fail");
    assert!(err.contains("ghost_sector"), "unexpected error: {err}");

    let self_link = build_territory_test_map(
        "{\n\"classname\" \"territory_link\"\n\"from_region\" \"bridge\"\n\
         \"to_region\" \"bridge\"\n}\n",
        true,
    );
    let err =
        compile_world(&territory_compile_input(self_link)).expect_err("self-loop link must fail");
    assert!(err.contains("itself"), "unexpected error: {err}");

    let missing_hq = build_territory_test_map("", false);
    let err = compile_world(&territory_compile_input(missing_hq))
        .expect_err("missing Allies HQ must fail");
    assert!(err.contains("Allies HQ"), "unexpected error: {err}");

    let conflict_hq = build_territory_test_map(
        "{\n\"classname\" \"team_hq\"\n\"team\" \"allies\"\n\
         \"region_id\" \"axis_hq\"\n}\n",
        true,
    );
    let err = compile_world(&territory_compile_input(conflict_hq))
        .expect_err("conflicting HQ team must fail");
    assert!(
        err.contains("conflicting HQ teams"),
        "unexpected error: {err}"
    );

    let bad_cap = build_territory_test_map(
        "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"missing\"\n\
         \"point_name\" \"B\"\n\"origin\" \"0 0 32\"\n}\n",
        true,
    );
    let err = compile_world(&territory_compile_input(bad_cap))
        .expect_err("capture point for unknown region must fail");
    assert!(err.contains("missing"), "unexpected error: {err}");
}

fn col_prop_glb() -> Vec<u8> {
    use crate::glb::{GeoAccum, GlbBuilder, oriented_box_mesh};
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
    let col = b.add_collision_mesh("col_crate", &v, &t).expect("col");
    let n0 = b.add_node("crate", Some(mesh), Vec3::ZERO, Vec::new());
    let n1 = b.add_node("col_wood_crate", Some(col), Vec3::ZERO, Vec::new());
    b.finish(vec![n0, n1]).expect("glb")
}

#[test]
fn instance_col_nodes_compile_into_solid_brushes_from_sources_and_search_dirs() {
    let instance = |path: &str, x: f32| EgwInstance {
        model_path: path.to_owned(),
        origin: [x, 0.0, 0.0],
        angles_deg: [0.0, 45.0, 0.0],
        scale: 1.0,
        hlod_cluster: None,
        gameplay_occluder: false,
        portal_area: -1,
        lod_models: Vec::new(),
    };
    let dir = std::env::temp_dir().join(format!("etgold-modkit-col-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("models")).expect("mkdir");
    fs::write(dir.join("models/disk_crate.glb"), col_prop_glb()).expect("write glb");

    let mut input = territory_compile_input(String::new());
    input.trenchbroom_map = None;
    input.instances = vec![
        instance("models/mem_crate.glb", 0.0),
        instance("models/disk_crate.glb", 512.0),
        instance("models/missing.glb", 1024.0),
    ];
    input
        .model_sources
        .insert("models/mem_crate.glb".to_owned(), col_prop_glb());
    input.model_search_dirs = vec![dir.clone()];
    let compiled = compile_world(&input).expect("compile");
    let _ = fs::remove_dir_all(&dir);

    assert_eq!(compiled.manifest.collision_brushes.len(), 2);
    let world = EgwCollisionWorld::from_manifest(&compiled.manifest, Vec::new());
    use etgold_physics::CollisionWorld;
    for x in [0.0f32, 512.0] {
        assert_ne!(
            world.point_contents(Vec3::new(x, 0.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );
        assert_eq!(
            world.point_contents(Vec3::new(x + 30.0, 30.0, 32.0), 0) & CONTENTS_SOLID,
            0
        );
    }
    let brush = &compiled.manifest.collision_brushes[0];
    assert_eq!(brush.planes.len(), 10);
    assert!(
        brush
            .planes
            .iter()
            .all(|p| p.surface_flags == etgold_physics::SURF_WOOD | etgold_physics::SURF_NODRAW)
    );
}

#[test]
fn stock_md3_col_proxy_compiles_into_solid_brush() {
    let mut input = territory_compile_input(String::new());
    input.trenchbroom_map = None;
    input.instances = vec![EgwInstance {
        model_path: "models/mapobjects/sandbags/sandbags.md3".to_owned(),
        origin: [128.0, 0.0, 0.0],
        angles_deg: [0.0, 0.0, 0.0],
        scale: 1.0,
        hlod_cluster: None,
        gameplay_occluder: false,
        portal_area: -1,
        lod_models: Vec::new(),
    }];
    input.model_sources.insert(
        "models/mapobjects/sandbags/sandbags.md3".to_owned(),
        col_prop_glb(),
    );
    let compiled = compile_world(&input).expect("compile");
    assert_eq!(compiled.manifest.collision_brushes.len(), 1);
    let world = EgwCollisionWorld::from_manifest(&compiled.manifest, Vec::new());
    use etgold_physics::CollisionWorld;
    assert_ne!(
        world.point_contents(Vec3::new(128.0, 0.0, 32.0), 0) & CONTENTS_SOLID,
        0
    );
}

#[test]
fn misc_gltf_prop_and_worldspawn_metadata_compile_into_egw() {
    let map = r#"
{
"classname" "worldspawn"
"message" "Bridgehead"
"sun_direction" "-0.5 -0.25 -0.82"
"sun_color" "255 204 153"
"sun_intensity" "2.75"
"ambient_color" "51 76.5 102"
"egw_command_map" "levelshots/bridgehead_cc.tga"
}
{
"classname" "misc_gltf_prop"
"model" "models/crate.glb"
"origin" "320 64 0"
"angles" "0 90 0"
"scale" "1.5"
"lod1_model" "models/crate_lod1.glb"
"lod1_dist" "3000"
"hlod_cluster" "7"
"gameplay_occluder" "1"
}
{
"classname" "misc_gltf_prop"
"model" "models/crate.glb"
"origin" "-320 0 0"
"angle" "45"
"hlod_cluster" "village_east"
}
{
"classname" "info_player_deathmatch"
"origin" "0 0 32"
}
"#;
    let mut input = territory_compile_input(map.to_owned());
    input
        .model_sources
        .insert("models/crate.glb".to_owned(), col_prop_glb());

    let compiled = compile_world(&input).expect("compile");
    let egw = &compiled.manifest;

    assert_eq!(egw.instances.len(), 2);
    assert!(!egw.entity_string.contains("misc_gltf_prop"));
    assert!(egw.entity_string.contains("info_player_deathmatch"));

    assert_eq!(egw.instances[0].model_path, "models/crate.glb");
    assert_eq!(egw.instances[0].origin, [320.0, 64.0, 0.0]);
    assert_eq!(egw.instances[0].angles_deg, [0.0, 90.0, 0.0]);
    assert_eq!(egw.instances[0].scale, 1.5);
    assert_eq!(egw.instances[0].hlod_cluster, Some(7));
    assert!(egw.instances[0].gameplay_occluder);
    assert_eq!(egw.instances[0].lod_models.len(), 1);
    assert_eq!(egw.instances[0].lod_models[0].max_distance, 3000.0);

    assert_eq!(egw.instances[1].angles_deg, [0.0, 45.0, 0.0]);
    assert!(egw.instances[1].hlod_cluster.is_some());

    assert_eq!(egw.collision_brushes.len(), 2);
    let world = EgwCollisionWorld::from_manifest(egw, Vec::new());
    use etgold_physics::CollisionWorld;
    assert_ne!(
        world.point_contents(Vec3::new(320.0, 64.0, 48.0), 0) & CONTENTS_SOLID,
        0
    );

    assert_eq!(egw.sun.direction, [-0.5, -0.25, -0.82]);
    assert!((egw.sun.color[0] - 1.0).abs() < 1e-4);
    assert!((egw.sun.color[1] - 0.8).abs() < 1e-4);
    assert!((egw.sun.color[2] - 0.6).abs() < 1e-4);
    assert_eq!(egw.sun.intensity, 2.75);
    assert!((egw.sun.ambient[0] - 0.2).abs() < 1e-4);
    assert!((egw.sun.ambient[1] - 0.3).abs() < 1e-4);
    assert!((egw.sun.ambient[2] - 0.4).abs() < 1e-4);

    let cm = egw.command_map.as_ref().expect("worldspawn command map");
    assert_eq!(cm.image_path, "levelshots/bridgehead_cc.tga");
}

#[test]
fn inline_brush_entities_emit_surfaces_and_origin_brush_pivot() {
    let mut map = String::from("{\n\"classname\" \"worldspawn\"\n}\n");

    // *1: sliding func_door with textured faces.
    map.push_str("{\n\"classname\" \"func_door\"\n\"angle\" \"90\"\n");
    push_axis_box_brush(
        &mut map,
        [0.0, 0.0, 0.0],
        [64.0, 8.0, 96.0],
        "textures/doors/door_metal",
    );
    map.push_str("}\n");

    // *2: rotating door with an origin brush centered at (100, 4, 48).
    map.push_str("{\n\"classname\" \"func_door_rotating\"\n\"distance\" \"90\"\n");
    push_axis_box_brush(
        &mut map,
        [100.0, 0.0, 0.0],
        [164.0, 8.0, 96.0],
        "textures/doors/door_wood",
    );
    push_axis_box_brush(
        &mut map,
        [96.0, 0.0, 44.0],
        [104.0, 8.0, 52.0],
        "textures/common/origin",
    );
    map.push_str("}\n");

    // *3: destructible func_explosive.
    map.push_str("{\n\"classname\" \"func_explosive\"\n\"health\" \"100\"\n");
    push_axis_box_brush(
        &mut map,
        [-64.0, 0.0, 0.0],
        [-32.0, 32.0, 64.0],
        "textures/town_wall/town_c38a",
    );
    map.push_str("}\n");

    // *4: invisible trigger_multiple (must compile collision brush, zero renderable faces).
    map.push_str("{\n\"classname\" \"trigger_multiple\"\n\"target\" \"door1\"\n");
    push_axis_box_brush(
        &mut map,
        [0.0, -32.0, 0.0],
        [64.0, 0.0, 64.0],
        "textures/common/trigger",
    );
    map.push_str("}\n");

    let compiled = compile_world(&territory_compile_input(map)).expect("compile");
    assert_eq!(compiled.manifest.inline_models.len(), 4);

    // *2 had its origin brush stripped and local bounds shifted by -(100, 4, 48).
    let rot_model = &compiled.manifest.inline_models[1];
    assert_eq!(rot_model.brushes.len(), 1);
    assert!((rot_model.mins[0] - 0.0).abs() < 1e-3);
    assert!((rot_model.maxs[0] - 64.0).abs() < 1e-3);
    assert!((rot_model.mins[1] - (-4.0)).abs() < 1e-3);
    assert!((rot_model.maxs[1] - 4.0).abs() < 1e-3);
    assert!(
        compiled
            .manifest
            .entity_string
            .contains("\"origin\" \"100 4 48\"")
    );

    let (_, surf_bytes) = compiled
        .extra_files
        .iter()
        .find(|(p, _)| p.ends_with(".egwsurf"))
        .expect("surface companion emitted for inline brushes");
    let table =
        EgwSurfaceTable::parse(std::str::from_utf8(surf_bytes).expect("utf8")).expect("parse");
    assert!(table.faces.is_empty());
    // 3 solid inline models * 6 faces each = 18 faces; trigger_multiple (*4) contributes 0.
    assert_eq!(table.inline_faces.len(), 18);
    assert_eq!(table.inline_faces_for(&compiled.manifest).count(), 18);
    assert!(table.inline_faces.iter().all(|f| f.model != 4));
    assert_eq!(
        table.inline_faces.iter().filter(|f| f.model == 1).count(),
        6
    );
    assert_eq!(
        table.inline_faces.iter().filter(|f| f.model == 2).count(),
        6
    );
    assert_eq!(
        table.inline_faces.iter().filter(|f| f.model == 3).count(),
        6
    );
}

#[test]
fn material_surface_flags_propagate_to_compiled_tile_layer_surface_flags() {
    use etgold_bsp::EgwMaterialRef;
    use etgold_physics::{SURF_GRASS, SURF_GRAVEL, SURF_RUBBLE, SURF_SNOW};

    let mut input = territory_compile_input(String::new());
    input.trenchbroom_map = None;
    input.materials = vec![
        EgwMaterialRef {
            name: "terrain/grass".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/temperate_sd/grass_path1".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: Some("textures/terrain/grass_orm.ktx2".to_owned()),
            orm_fallback_path: Some("textures/terrain/grass_orm.png".to_owned()),
            surface_flags: SURF_GRASS,
            uv_world_size: Some(256.0),
        },
        EgwMaterialRef {
            name: "terrain/gravel".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/temperate_sd/dirt3".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: SURF_GRAVEL,
            uv_world_size: None,
        },
        EgwMaterialRef {
            name: "terrain/rock".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/temperate_sd/rock_gray".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: SURF_RUBBLE,
            uv_world_size: None,
        },
        EgwMaterialRef {
            name: "terrain/snow".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/snow_sd/snow_01".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: SURF_SNOW,
            uv_world_size: None,
        },
    ];
    input.heightfields = vec![
        HeightfieldTileInput {
            origin_xy: [-1024.0, -1024.0],
            tile_size: 1024.0,
            min_z: 0.0,
            max_z: 128.0,
            resolution: 3,
            samples: vec![0; 9],
            surface_flags: 0,
            splat_path: Some("maps/territory_test/splat_0.tga".to_owned()),
            material_layers: vec![
                "terrain/grass".to_owned(),
                "terrain/gravel".to_owned(),
                "terrain/rock".to_owned(),
                "terrain/snow".to_owned(),
            ],
        },
        HeightfieldTileInput {
            origin_xy: [0.0, -1024.0],
            tile_size: 1024.0,
            min_z: 0.0,
            max_z: 128.0,
            resolution: 3,
            samples: vec![0; 9],
            surface_flags: 0,
            splat_path: None,
            material_layers: Vec::new(),
        },
    ];

    let compiled = compile_world(&input).expect("compile");
    assert_eq!(
        compiled.manifest.materials[0].orm_ktx2_path.as_deref(),
        Some("textures/terrain/grass_orm.ktx2")
    );
    assert_eq!(
        compiled.manifest.materials[0].orm_fallback_path.as_deref(),
        Some("textures/terrain/grass_orm.png")
    );
    assert_eq!(compiled.manifest.materials[0].surface_flags, SURF_GRASS);
    assert_eq!(
        compiled.manifest.tiles[0].layer_surface_flags,
        vec![SURF_GRASS, SURF_GRAVEL, SURF_RUBBLE, SURF_SNOW]
    );
    assert!(compiled.manifest.tiles[1].layer_surface_flags.is_empty());
}

#[test]
fn scenario_brush_yields_z_up_bounds_without_an_inline_model() {
    let mut map = String::from("{\n\"classname\" \"worldspawn\"\n}\n");
    let mut zone = String::from("{\n\"classname\" \"egw_scenario_zone\"\n\"zone_id\" \"yard\"\n");
    push_axis_box_brush(
        &mut zone,
        [0., -64., 16.],
        [128., 64., 144.],
        "textures/common/trigger",
    );
    zone.push_str("}\n");
    map.push_str(&zone);
    let inspection = super::inspect_trenchbroom_map(&map).unwrap();
    assert_eq!(
        inspection.scenario_zones["yard"],
        (Vec3::new(64., 0., 80.), Vec3::splat(64.))
    );
    assert!(super::inspect_trenchbroom_map(&format!("{map}{zone}")).is_err());
    let compiled = compile_world(&territory_compile_input(map)).unwrap();
    assert!(compiled.manifest.inline_models.is_empty());
    assert!(
        !compiled
            .manifest
            .entity_string
            .contains("egw_scenario_zone")
    );
}
