use std::collections::HashMap;

use etgold_bsp::{EGW_FORMAT_VERSION, EgwBrushPlane, EgwSunLight};

use super::*;

fn box_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
    EgwCollisionBrush {
        mins,
        maxs,
        contents: CONTENTS_SOLID,
        planes: vec![
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -mins[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: maxs[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -mins[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: maxs[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -mins[2],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs[2],
                surface_flags: 0,
            },
        ],
    }
}

fn test_manifest(brushes: Vec<EgwCollisionBrush>) -> EgwManifest {
    EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "probe_test".to_owned(),
        world_mins: [-512.0, -512.0, 0.0],
        world_maxs: [512.0, 512.0, 256.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: String::new(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles: Vec::new(),
        instances: Vec::new(),
        collision_brushes: brushes,
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    }
}

fn ent(pairs: &[(&str, &str)]) -> BspEntity {
    let mut properties = HashMap::new();
    for &(k, v) in pairs {
        properties.insert(k.to_owned(), v.to_owned());
    }
    BspEntity { properties }
}

#[test]
fn roofed_bunker_interior_has_dramatically_lower_sky_visibility_than_outdoor_cells() {
    // Enclosed bunker spanning [-128..128, -128..128, 0..128] with roof + 4 thick walls.
    let brushes = vec![
        box_brush([-160.0, -160.0, 128.0], [160.0, 160.0, 160.0]), // roof
        box_brush([-160.0, -160.0, 0.0], [-128.0, 160.0, 128.0]),  // west wall
        box_brush([128.0, -160.0, 0.0], [160.0, 160.0, 128.0]),    // east wall
        box_brush([-128.0, -160.0, 0.0], [128.0, -128.0, 128.0]),  // south wall
        box_brush([-128.0, 128.0, 0.0], [128.0, 160.0, 128.0]),    // north wall
    ];
    let manifest = test_manifest(brushes);
    let config = ProbeBakeConfig {
        cell_size: [64.0, 64.0, 64.0],
        sky_ray_count: 24,
        ..ProbeBakeConfig::default()
    };
    let (grid, volume) = bake_probe_grid(&manifest, &[], &config).expect("bake probe grid");
    assert!(grid.cells.len() <= MAX_EGW_PROBE_CELLS);
    assert_eq!(volume.mins, grid.mins);

    let indoor = sample_probe_grid(&grid, Vec3::new(0.0, 0.0, 64.0));
    let outdoor = sample_probe_grid(&grid, Vec3::new(384.0, 384.0, 64.0));
    assert!(
        indoor.sky_visibility < 0.1,
        "bunker interior sky_visibility should be near 0, got {}",
        indoor.sky_visibility
    );
    assert!(
        outdoor.sky_visibility > 0.9,
        "outdoor sky_visibility should be near 1, got {}",
        outdoor.sky_visibility
    );
}

#[test]
fn interior_light_illuminates_bunker_with_falloff_and_wall_occlusion() {
    // Dividing wall at x = [0..32] separating west room (-128..0) from east room (32..256).
    let brushes = vec![
        box_brush([-160.0, -160.0, 128.0], [288.0, 160.0, 160.0]), // roof
        box_brush([0.0, -160.0, 0.0], [32.0, 160.0, 128.0]),       // dividing wall
    ];
    let manifest = test_manifest(brushes);
    let entities = vec![ent(&[
        ("classname", "light"),
        ("origin", "-64 0 64"),
        ("light", "260"),
        ("_color", "1.0 0.7 0.3"),
        ("intensity", "1.2"),
    ])];
    let config = ProbeBakeConfig {
        cell_size: [64.0, 64.0, 64.0],
        ..ProbeBakeConfig::default()
    };
    let (grid, _) = bake_probe_grid(&manifest, &entities, &config).expect("bake with lights");

    let near_light = sample_probe_grid(&grid, Vec3::new(-64.0, 0.0, 64.0));
    let behind_wall = sample_probe_grid(&grid, Vec3::new(96.0, 0.0, 64.0));
    assert!(near_light.irradiance[0] > 0.5);
    assert!(near_light.irradiance[0] > near_light.irradiance[2]);
    assert!(
        behind_wall.irradiance[0] < near_light.irradiance[0] * 0.1,
        "dividing wall must occlude interior point light"
    );
}

#[test]
fn probe_baker_auto_coarsens_to_respect_max_egw_probe_cells() {
    let mut manifest = test_manifest(Vec::new());
    manifest.world_mins = [-16_384.0, -16_384.0, -512.0];
    manifest.world_maxs = [16_384.0, 16_384.0, 2_048.0];
    let config = ProbeBakeConfig {
        cell_size: [64.0, 64.0, 64.0], // would be >10M cells without coarsening
        max_cells: 4_096,
        sky_ray_count: 8,
        ..ProbeBakeConfig::default()
    };
    let (grid, volume) = bake_probe_grid(&manifest, &[], &config).expect("coarsened bake");
    assert!(grid.cells.len() <= 4_096);
    assert!(grid.cells.len() <= MAX_EGW_PROBE_CELLS);
    assert!(volume.cell_size[0] > 64.0);
}

#[test]
fn epv1_binary_codec_roundtrips_and_rejects_malformed_or_truncated_bytes() {
    let manifest = test_manifest(Vec::new());
    let config = ProbeBakeConfig {
        cell_size: [256.0, 256.0, 128.0],
        ..ProbeBakeConfig::default()
    };
    let (grid, _) = bake_probe_grid(&manifest, &[], &config).expect("bake");
    let encoded = grid.encode_epv1().expect("encode EPV1");
    let decoded = ProbeGrid::decode_epv1(&encoded).expect("decode EPV1");
    assert_eq!(decoded, grid);

    // Truncated header & body fail cleanly.
    assert!(ProbeGrid::decode_epv1(&encoded[..10]).is_err());
    assert!(ProbeGrid::decode_epv1(&encoded[..encoded.len() - 4]).is_err());

    // Bad magic fails cleanly.
    let mut bad_magic = encoded.clone();
    bad_magic[0] = b'X';
    assert!(ProbeGrid::decode_epv1(&bad_magic).is_err());

    // Oversized dims exceeding MAX_EGW_PROBE_CELLS fail cleanly without OOM.
    let mut huge_dims = encoded;
    huge_dims[32..36].copy_from_slice(&1024u32.to_le_bytes());
    huge_dims[36..40].copy_from_slice(&1024u32.to_le_bytes());
    huge_dims[40..44].copy_from_slice(&1024u32.to_le_bytes());
    assert!(ProbeGrid::decode_epv1(&huge_dims).is_err());
}

#[test]
fn extract_portal_areas_and_prefabs_parses_trenchbroom_entities() {
    let entities = vec![
        ent(&[
            ("classname", "func_portal_area"),
            ("area_id", "0"),
            ("mins", "-256 -256 0"),
            ("maxs", "256 256 192"),
            ("connected_areas", "1, 2"),
        ]),
        ent(&[
            ("classname", "info_portal_area"),
            ("origin", "512 0 64"),
            ("size", "256 256 128"),
            ("connected_areas", "0"),
        ]),
        ent(&[
            ("classname", "misc_bsp_prefab"),
            ("bsp_path", "\\maps\\prefabs\\bunker_west.bsp"),
            ("origin", "128 -64 16"),
            ("angles", "0 90 0"),
            ("portal_area", "0"),
        ]),
    ];
    let (areas, prefabs) = extract_portal_areas_and_prefabs(&entities);
    assert_eq!(areas.len(), 2);
    assert_eq!(areas[0].area_id, 0);
    assert_eq!(areas[0].connected_areas, vec![1, 2]);
    assert_eq!(areas[1].area_id, 1);
    assert_eq!(prefabs.len(), 1);
    assert_eq!(prefabs[0].bsp_path, "maps/prefabs/bunker_west.bsp");
    assert_eq!(prefabs[0].angles_deg, [0.0, 90.0, 0.0]);
    assert_eq!(prefabs[0].portal_area, 0);
}
