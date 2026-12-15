use std::collections::BTreeMap;

use glam::Vec3;

use super::*;

#[test]
fn bsp_stand_in_carries_entities_and_world_and_inline_model_bounds() {
    let mut manifest = sample_manifest();
    manifest.entity_string = "{\n\"classname\" \"worldspawn\"\n}\n{\n\"classname\" \"vehicle_spawn\"\n\"origin\" \"1 2 3\"\n}\n".to_owned();
    manifest.inline_models = vec![EgwInlineModel {
        mins: [64.0, 0.0, 0.0],
        maxs: [0.0, 32.0, 16.0],
        brushes: Vec::new(),
    }];
    let bsp = crate::BspMap::from_egw_manifest(&manifest);
    assert_eq!(bsp.entities.len(), 2);
    assert_eq!(bsp.models.len(), 2);
    assert_eq!(bsp.models[0].mins, Vec3::from_array(manifest.world_mins));
    assert_eq!(bsp.models[0].maxs, Vec3::from_array(manifest.world_maxs));
    // Inverted authored bounds are normalised like `EgwCollisionWorld` does.
    assert_eq!(bsp.models[1].mins, Vec3::new(0.0, 0.0, 0.0));
    assert_eq!(bsp.models[1].maxs, Vec3::new(64.0, 32.0, 16.0));
    assert!(bsp.faces.is_empty() && bsp.brushes.is_empty() && bsp.leaves.is_empty());
}

#[test]
fn bsp_stand_in_populates_worldspawn_mapcoords_from_command_map() {
    // Case 1: worldspawn without mapcoords gets populated from manifest.command_map.
    let manifest = sample_manifest();
    let bsp = crate::BspMap::from_egw_manifest(&manifest);
    let ws = bsp.worldspawn().expect("worldspawn present");
    assert_eq!(ws.get("mapcoordsmins"), Some("-16384 16384"));
    assert_eq!(ws.get("mapcoordsmaxs"), Some("16384 -16384"));

    // Case 2: empty entity_string synthesizes a worldspawn entity carrying mapcoords.
    let mut empty_ent_manifest = sample_manifest();
    empty_ent_manifest.entity_string.clear();
    let bsp_empty = crate::BspMap::from_egw_manifest(&empty_ent_manifest);
    let ws_empty = bsp_empty.worldspawn().expect("synthesized worldspawn");
    assert_eq!(ws_empty.get("mapcoordsmins"), Some("-16384 16384"));
    assert_eq!(ws_empty.get("mapcoordsmaxs"), Some("16384 -16384"));

    // Case 3: explicit mapcoords already authored in entity_string are preserved.
    let mut custom = sample_manifest();
    custom.entity_string = concat!(
        "{\n\"classname\" \"worldspawn\"\n",
        "\"mapcoordsmins\" \"-100 100\"\n",
        "\"mapcoordsmaxs\" \"100 -100\"\n}\n",
    )
    .to_owned();
    let bsp_custom = crate::BspMap::from_egw_manifest(&custom);
    let ws_custom = bsp_custom.worldspawn().expect("custom worldspawn");
    assert_eq!(ws_custom.get("mapcoordsmins"), Some("-100 100"));
    assert_eq!(ws_custom.get("mapcoordsmaxs"), Some("100 -100"));
}

fn sample_manifest() -> EgwManifest {
    EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "test_valley".to_owned(),
        world_mins: [-16_384.0, -16_384.0, -512.0],
        world_maxs: [16_384.0, 16_384.0, 4_096.0],
        navmesh_path: Some("maps/test_valley.nav".to_owned()),
        grass_mask_path: Some("maps/test_valley/grass_mask.tga".to_owned()),
        entity_string: "{\n\"classname\" \"worldspawn\"\n}\n".to_owned(),
        territory_links: vec![("hq_allies".to_owned(), "bridge".to_owned())],
        interior_lightmaps: vec!["maps/test_valley/lm_0000.tga".to_owned()],
        sun: EgwSunLight::default(),
        probe_volume: Some(EgwProbeVolume {
            mins: [-1024.0, -1024.0, 0.0],
            maxs: [1024.0, 1024.0, 512.0],
            cell_size: [256.0, 256.0, 128.0],
            probe_data_path: Some("maps/test_valley/probes.bin".to_owned()),
        }),
        command_map: Some(EgwCommandMap {
            image_path: "levelshots/test_valley_cc.tga".to_owned(),
            world_mins_xy: [-16_384.0, -16_384.0],
            world_maxs_xy: [16_384.0, 16_384.0],
        }),
        tiles: vec![EgwHeightfieldTile {
            origin_xy: [-4096.0, -4096.0],
            tile_size: 8192.0,
            resolution: 65,
            min_z: -128.0,
            max_z: 1024.0,
            height_path: "maps/test_valley/tile_0_0.ehf".to_owned(),
            splat_path: Some("maps/test_valley/tile_0_0_splat.png".to_owned()),
            surface_flags: 0x0010_0000,
            material_layers: vec!["grass".to_owned(), "rock".to_owned()],
            layer_surface_flags: vec![0x0008_0000, 0x0100_0000],
        }],
        instances: vec![EgwInstance {
            model_path: "models/mapobjects/barn.glb".to_owned(),
            origin: [128.0, -256.0, 64.0],
            angles_deg: [0.0, 90.0, 0.0],
            scale: 1.0,
            hlod_cluster: Some(3),
            gameplay_occluder: true,
            portal_area: 0,
            lod_models: vec![EgwLodEntry {
                max_distance: 2048.0,
                model_path: "models/mapobjects/barn_lod1.glb".to_owned(),
            }],
        }],
        collision_brushes: vec![EgwCollisionBrush {
            mins: [0.0, 0.0, 0.0],
            maxs: [64.0, 64.0, 128.0],
            contents: 1,
            planes: vec![
                EgwBrushPlane {
                    normal: [1.0, 0.0, 0.0],
                    dist: 64.0,
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [-1.0, 0.0, 0.0],
                    dist: 0.0,
                    surface_flags: 0,
                },
            ],
        }],
        inline_models: vec![EgwInlineModel {
            mins: [-32.0, -8.0, 0.0],
            maxs: [32.0, 8.0, 96.0],
            brushes: vec![EgwCollisionBrush {
                mins: [-32.0, -8.0, 0.0],
                maxs: [32.0, 8.0, 96.0],
                contents: 1,
                planes: vec![EgwBrushPlane {
                    normal: [0.0, 0.0, 1.0],
                    dist: 96.0,
                    surface_flags: 0,
                }],
            }],
        }],
        portal_areas: vec![
            EgwPortalArea {
                area_id: 0,
                mins: [-512.0, -512.0, 0.0],
                maxs: [0.0, 512.0, 256.0],
                connected_areas: vec![1],
            },
            EgwPortalArea {
                area_id: 1,
                mins: [0.0, -512.0, 0.0],
                maxs: [512.0, 512.0, 256.0],
                connected_areas: vec![0],
            },
        ],
        bsp_prefabs: vec![EgwBspPrefab {
            bsp_path: "maps/prefabs/bunker.bsp".to_owned(),
            origin: [512.0, 256.0, 0.0],
            angles_deg: [0.0, 180.0, 0.0],
            portal_area: 1,
        }],
        territories: vec![
            EgwTerritoryRegion {
                id: "hq_allies".to_owned(),
                name: "Allied HQ".to_owned(),
                mins: [-4000.0, -1000.0, -100.0],
                maxs: [-2000.0, 1000.0, 500.0],
                is_hq_team: Some("allies".to_owned()),
            },
            EgwTerritoryRegion {
                id: "bridge".to_owned(),
                name: "Stone Bridge".to_owned(),
                mins: [-500.0, -500.0, -100.0],
                maxs: [500.0, 500.0, 500.0],
                is_hq_team: None,
            },
        ],
        materials: vec![EgwMaterialRef {
            name: "grass".to_owned(),
            ktx2_path: Some("textures/terrain/grass.ktx2".to_owned()),
            fallback_path: "textures/terrain/grass.tga".to_owned(),
            normal_ktx2_path: Some("textures/terrain/grass_n.ktx2".to_owned()),
            normal_fallback_path: Some("textures/terrain/grass_n.png".to_owned()),
            orm_ktx2_path: Some("textures/terrain/grass_orm.ktx2".to_owned()),
            orm_fallback_path: Some("textures/terrain/grass_orm.png".to_owned()),
            surface_flags: 0x0008_0000,
            uv_world_size: None,
        }],
        grass_layers: vec![EgwGrassLayer {
            min_z: -128.0,
            max_z: 1024.0,
            edge_bias: 0.25,
            seed: 42,
            cards: 2,
            material_weights: BTreeMap::from([("grass".to_owned(), 1.0)]),
            ..EgwGrassLayer::with_defaults("meadow", "models/foliage/grassfoliage1")
        }],
    }
}

#[test]
fn grass_weights_resolve_by_material_name_not_channel_order() {
    let manifest = sample_manifest();
    let mut tile = manifest.tiles[0].clone();
    let layer = &manifest.grass_layers[0];
    // `grass` is channel R here, then moved to channel B: affinity follows the name.
    assert_eq!(
        manifest.grass_channel_weights(layer, &tile),
        [1.0, 0.0, 0.0, 0.0]
    );
    tile.material_layers = vec!["snow".to_owned(), "rock".to_owned(), "grass".to_owned()];
    assert_eq!(
        manifest.grass_channel_weights(layer, &tile),
        [0.0, 0.0, 1.0, 0.0]
    );
    assert_eq!(manifest.tile_splat_channel_count(&tile), 3);

    // Empty weights grow on every channel the terrain actually blends.
    let anywhere = EgwGrassLayer::with_defaults("anywhere", "models/foliage/grassfoliage1");
    assert_eq!(
        manifest.grass_channel_weights(&anywhere, &tile),
        [1.0, 1.0, 1.0, 0.0]
    );

    // Tiles without `material_layers` bind channels to the manifest `materials` order.
    tile.material_layers.clear();
    assert_eq!(manifest.tile_splat_channel_materials(&tile), vec!["grass"]);
    assert_eq!(
        manifest.grass_channel_weights(layer, &tile),
        [1.0, 0.0, 0.0, 0.0]
    );
}

#[test]
fn rejects_invalid_grass_layer_look_and_weights() {
    let mut bad_cards = sample_manifest();
    bad_cards.grass_layers[0].cards = 0;
    assert!(bad_cards.validate().is_err());

    let mut bad_cutoff = sample_manifest();
    bad_cutoff.grass_layers[0].alpha_cutoff = 0.01;
    assert!(bad_cutoff.validate().is_err());

    let mut bad_weight = sample_manifest();
    bad_weight.grass_layers[0]
        .material_weights
        .insert("rock".to_owned(), -1.0);
    assert!(bad_weight.validate().is_err());
}

#[test]
fn round_trip_parse_and_serialize_manifest() {
    let original = sample_manifest();
    assert!(!original.exceeds_recommended_bounds());

    let toml_text = original
        .to_manifest_string()
        .expect("manifest must serialize to TOML");
    let reparsed = EgwManifest::parse(&toml_text).expect("serialized TOML must parse");
    assert_eq!(reparsed, original);
}

#[test]
fn embedded_scenario_survives_rename_and_supersedes_old_map_profile() {
    let mut map = sample_manifest();
    map.version = crate::scenario::FORMAT;
    map.scenario = Some("version = 1\n[radio.sites]\npump = 'pump_order'\n".into());
    let mut digest = None;
    for name in ["norddal", "community_outpost"] {
        map.name = name.to_owned();
        let loaded = EgwManifest::parse(&map.to_manifest_string().unwrap()).unwrap();
        let def = crate::scenario::Definition::load(&loaded).unwrap();
        assert!(!def.legacy && def.escort.is_none());
        assert_eq!(def.radio.sites["pump"], "pump_order");
        assert_eq!(*digest.get_or_insert(def.digest), def.digest);
    }
}

#[test]
fn rejects_hard_coord_bound_and_flags_recommended_bounds() {
    let mut recommended = sample_manifest();
    recommended.world_maxs = [50_000.0, 16_384.0, 4_096.0];
    assert!(recommended.exceeds_recommended_bounds());
    let text = recommended
        .to_manifest_string()
        .expect("within hard bound must serialize");
    assert!(EgwManifest::parse(&text).is_ok());

    let mut oob = sample_manifest();
    oob.world_maxs = [EGW_HARD_COORD_BOUND + 1.0, 1000.0, 1000.0];
    let oob_text = oob.to_manifest_string().expect("serialize oob");
    assert!(matches!(
        EgwManifest::parse(&oob_text),
        Err(EgwError::OutOfBounds(_))
    ));

    let mut neg_oob = sample_manifest();
    neg_oob.world_mins = [-EGW_HARD_COORD_BOUND - 0.5, -1000.0, -100.0];
    let neg_text = neg_oob.to_manifest_string().expect("serialize neg oob");
    assert!(matches!(
        EgwManifest::parse(&neg_text),
        Err(EgwError::OutOfBounds(_))
    ));
}

#[test]
fn rejects_version_size_and_cap_violations() {
    // Oversized manifest
    let huge = "a".repeat(MAX_EGW_MANIFEST_BYTES + 1);
    assert!(matches!(EgwManifest::parse(&huge), Err(EgwError::TooLarge)));

    // Wrong version
    let mut bad_ver = sample_manifest();
    bad_ver.version = 2;
    let bad_ver_text = bad_ver.to_manifest_string().expect("serialize");
    assert!(matches!(
        EgwManifest::parse(&bad_ver_text),
        Err(EgwError::UnsupportedVersion)
    ));

    // Tile resolution cap
    let mut bad_res = sample_manifest();
    bad_res.tiles[0].resolution = MAX_EGW_TILE_RESOLUTION + 1;
    let bad_res_text = bad_res.to_manifest_string().expect("serialize");
    assert!(matches!(
        EgwManifest::parse(&bad_res_text),
        Err(EgwError::LimitExceeded(_))
    ));

    // LODs per instance cap
    let mut bad_lods = sample_manifest();
    bad_lods.instances[0].lod_models = (0..=MAX_EGW_LODS_PER_INSTANCE)
        .map(|i| EgwLodEntry {
            max_distance: 100.0 * (i as f32 + 1.0),
            model_path: format!("models/lod_{i}.glb"),
        })
        .collect();
    let bad_lods_text = bad_lods.to_manifest_string().expect("serialize");
    assert!(matches!(
        EgwManifest::parse(&bad_lods_text),
        Err(EgwError::LimitExceeded(_))
    ));

    // Planes per brush cap
    let mut bad_planes = sample_manifest();
    bad_planes.collision_brushes[0].planes = (0..=MAX_EGW_PLANES_PER_BRUSH)
        .map(|_| EgwBrushPlane {
            normal: [0.0, 0.0, 1.0],
            dist: 1.0,
            surface_flags: 0,
        })
        .collect();
    let bad_planes_text = bad_planes.to_manifest_string().expect("serialize");
    assert!(matches!(
        EgwManifest::parse(&bad_planes_text),
        Err(EgwError::LimitExceeded(_))
    ));

    // Probe volume cell cap
    let mut bad_probes = sample_manifest();
    bad_probes.probe_volume = Some(EgwProbeVolume {
        mins: [0.0, 0.0, 0.0],
        maxs: [4096.0, 4096.0, 4096.0],
        cell_size: [16.0, 16.0, 16.0],
        probe_data_path: None,
    });
    let bad_probes_text = bad_probes.to_manifest_string().expect("serialize");
    assert!(matches!(
        EgwManifest::parse(&bad_probes_text),
        Err(EgwError::LimitExceeded(_))
    ));

    // Unsafe traversal path rejected
    let mut bad_path = sample_manifest();
    bad_path.tiles[0].height_path = "../secrets/tile.ehf".to_owned();
    let bad_path_text = bad_path.to_manifest_string().expect("serialize");
    assert!(matches!(
        EgwManifest::parse(&bad_path_text),
        Err(EgwError::Parse(_))
    ));
}

#[test]
fn foliage_follows_both_terrain_triangles_at_a_cliff() {
    // Only the southeast corner rises. Bilinear interpolation would lift the
    // diagonal midpoint and the northwest triangle above the actual ground.
    let sample = |u, v| {
        sample_heightfield_surface(
            2,
            2,
            64.0,
            u,
            v,
            |x, y| {
                if (x, y) == (1, 0) { 64.0 } else { 0.0 }
            },
        )
    };
    assert_eq!(sample(0.5, 0.5).unwrap().0, 0.0);
    assert_eq!(sample(0.25, 0.75), Some((0.0, Vec3::Z)));
    let (z, n) = sample(0.75, 0.25).unwrap();
    assert_eq!(z, 32.0);
    assert!((n - Vec3::new(-1.0, 1.0, 1.0).normalize()).length() < 1e-6);
    assert_eq!(sample(1.0, 0.0).unwrap().0, 64.0);
    assert_eq!(sample(f32::NAN, 0.0), None);
}

#[test]
fn ehf1_encode_decode_bilinear_sampling_and_corrupt_rejection() {
    // 3x3 heightfield sloping uniformly upward along +X from z=0 to z=256 over tile_size=512
    // (slope dh/dx = 0.5, dh/dy = 0.0).
    let samples = vec![
        0_u16,
        u16::MAX / 2,
        u16::MAX,
        0,
        u16::MAX / 2,
        u16::MAX,
        0,
        u16::MAX / 2,
        u16::MAX,
    ];
    let tile = EgwHeightfieldTileData {
        width: 3,
        height: 3,
        min_z: 0.0,
        max_z: 256.0,
        samples,
    };

    let encoded = tile.encode_ehf();
    assert_eq!(&encoded[0..4], &EHF_MAGIC);
    assert_eq!(encoded.len(), 20 + 9 * 2);

    let decoded = EgwHeightfieldTileData::decode_ehf(&encoded).expect("valid EHF1 must decode");
    assert_eq!(decoded, tile);

    // Bilinear height checks
    assert!((decoded.sample_height_at_uv(0.0, 0.5) - 0.0).abs() < 1e-2);
    assert!((decoded.sample_height_at_uv(0.25, 0.5) - 64.0).abs() < 1e-2);
    assert!((decoded.sample_height_at_uv(0.5, 0.5) - 128.0).abs() < 1e-2);
    assert!((decoded.sample_height_at_uv(1.0, 0.5) - 256.0).abs() < 1e-2);

    // Surface normal on slope z = 0.5 * x should be (-0.5, 0.0, 1.0).normalize()
    let expected_n = Vec3::new(-0.5, 0.0, 1.0).normalize();
    let sampled_n = decoded.sample_normal_at_uv(0.5, 0.5, 512.0);
    assert!(
        (sampled_n - expected_n).length() < 1e-3,
        "expected normal {expected_n:?}, got {sampled_n:?}"
    );
    assert!(sampled_n.z > 0.0);

    // Reject truncated header
    assert!(matches!(
        EgwHeightfieldTileData::decode_ehf(&encoded[..10]),
        Err(EgwError::InvalidHeightfield(_))
    ));

    // Reject truncated payload
    assert!(matches!(
        EgwHeightfieldTileData::decode_ehf(&encoded[..encoded.len() - 2]),
        Err(EgwError::InvalidHeightfield(_))
    ));

    // Reject bad magic
    let mut bad_magic = encoded.clone();
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert!(matches!(
        EgwHeightfieldTileData::decode_ehf(&bad_magic),
        Err(EgwError::InvalidHeightfield(_))
    ));

    // Reject excessive resolution (OOM defense)
    let mut huge_res = encoded.clone();
    huge_res[4..8].copy_from_slice(&(MAX_EGW_TILE_RESOLUTION + 1).to_le_bytes());
    assert!(matches!(
        EgwHeightfieldTileData::decode_ehf(&huge_res),
        Err(EgwError::InvalidHeightfield(_))
    ));

    // Reject inverted min_z > max_z
    let mut bad_z = encoded;
    bad_z[12..16].copy_from_slice(&500.0_f32.to_le_bytes());
    bad_z[16..20].copy_from_slice(&100.0_f32.to_le_bytes());
    assert!(matches!(
        EgwHeightfieldTileData::decode_ehf(&bad_z),
        Err(EgwError::InvalidHeightfield(_))
    ));
}

#[test]
fn surface_table_round_trips_and_rejects_bad_faces() {
    let face = EgwBrushFace {
        brush: 0,
        plane: 4,
        shader: "textures/town_wall/town_c38a".to_owned(),
        s: [2.0, 0.0, 0.0, 16.0],
        t: [0.0, -2.0, 0.0, 0.0],
    };
    let table = EgwSurfaceTable {
        version: EGW_SURFACE_FORMAT_VERSION,
        faces: vec![face.clone()],
        inline_faces: Vec::new(),
    };
    let text = table.to_toml_string().expect("serialize");
    assert!(
        !text.contains("inline_faces"),
        "empty inline_faces must be omitted for v1 backward compatibility"
    );
    assert_eq!(EgwSurfaceTable::parse(&text).expect("parse"), table);
    assert_eq!(
        EgwSurfaceTable::vfs_path("ironvalley"),
        "maps/ironvalley.egwsurf"
    );
    assert_eq!(
        EgwSurfaceTable::vfs_path("maps/ironvalley.egw"),
        "maps/ironvalley.egwsurf"
    );

    let mut bad = table.clone();
    bad.faces[0].shader = "x".repeat(MAX_EGW_SHADER_NAME_LEN + 1);
    assert!(bad.validate().is_err());
    bad.faces[0].shader = "/abs/path".to_owned();
    assert!(bad.validate().is_err());
    bad.faces[0] = EgwBrushFace {
        s: [f32::NAN, 0.0, 0.0, 0.0],
        ..face
    };
    assert!(bad.validate().is_err());
    bad.version = 99;
    assert!(matches!(bad.validate(), Err(EgwError::UnsupportedVersion)));
    assert!(matches!(
        EgwSurfaceTable::parse(&" ".repeat(MAX_EGW_SURFACE_BYTES + 1)),
        Err(EgwError::TooLarge)
    ));
}

#[test]
fn inline_brush_faces_round_trip_filter_and_validate() {
    let inline_face = EgwInlineBrushFace {
        model: 1,
        brush: 0,
        plane: 0,
        shader: "textures/doors/door_metal".to_owned(),
        s: [1.0, 0.0, 0.0, 4.0],
        t: [0.0, 0.0, -1.0, 0.0],
    };
    let stale_model = EgwInlineBrushFace {
        model: 9,
        ..inline_face.clone()
    };
    let table = EgwSurfaceTable {
        version: EGW_SURFACE_FORMAT_VERSION,
        faces: Vec::new(),
        inline_faces: vec![inline_face.clone(), stale_model],
    };
    assert!(!table.is_empty());
    let text = table.to_toml_string().expect("serialize");
    let parsed = EgwSurfaceTable::parse(&text).expect("round-trip parse");
    assert_eq!(parsed, table);

    let mut manifest = sample_manifest();
    manifest.inline_models = vec![EgwInlineModel {
        mins: [0.0, 0.0, 0.0],
        maxs: [64.0, 8.0, 96.0],
        brushes: vec![EgwCollisionBrush {
            mins: [0.0, 0.0, 0.0],
            maxs: [64.0, 8.0, 96.0],
            contents: 1,
            planes: vec![EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: 8.0,
                surface_flags: 0,
            }],
        }],
    }];
    let resolved: Vec<&EgwInlineBrushFace> = parsed.inline_faces_for(&manifest).collect();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0], &inline_face);

    let mut bad_model_zero = table.clone();
    bad_model_zero.inline_faces[0].model = 0;
    assert!(matches!(
        bad_model_zero.validate(),
        Err(EgwError::OutOfBounds(_))
    ));

    let mut bad_shader = table.clone();
    bad_shader.inline_faces[0].shader = "../escape".to_owned();
    assert!(bad_shader.validate().is_err());

    let mut bad_proj = table;
    bad_proj.inline_faces[0].t[1] = f32::INFINITY;
    assert!(matches!(bad_proj.validate(), Err(EgwError::OutOfBounds(_))));
}

#[test]
fn parses_legacy_manifest_without_layer_surface_flags_or_orm_paths() {
    let legacy_toml = r#"
version = 1
name = "legacy_valley"
world_mins = [-4096.0, -4096.0, -128.0]
world_maxs = [4096.0, 4096.0, 1024.0]

[[tiles]]
origin_xy = [-4096.0, -4096.0]
tile_size = 8192.0
resolution = 17
min_z = -64.0
max_z = 512.0
height_path = "maps/legacy_valley/tile_0.ehf"
splat_path = "maps/legacy_valley/tile_0_splat.png"
surface_flags = 524288
material_layers = ["grass", "rock"]

[[materials]]
name = "grass"
fallback_path = "textures/terrain/grass.tga"
"#;
    let parsed = EgwManifest::parse(legacy_toml).expect("legacy manifest must still parse");
    assert!(parsed.tiles[0].layer_surface_flags.is_empty());
    assert_eq!(parsed.materials[0].surface_flags, 0);
    assert!(parsed.materials[0].orm_ktx2_path.is_none());
    assert!(parsed.materials[0].orm_fallback_path.is_none());
    let resolved = parsed.resolve_tile_layer_surface_flags(&parsed.tiles[0]);
    assert!(resolved.is_empty());
}

#[test]
fn validates_layer_surface_flags_and_material_orm_paths() {
    let mut too_many = sample_manifest();
    too_many.tiles[0].layer_surface_flags = vec![0; MAX_EGW_MATERIAL_LAYERS_PER_TILE + 1];
    let err = too_many.validate();
    assert!(matches!(err, Err(EgwError::LimitExceeded(_))));

    let mut bad_orm_ktx2 = sample_manifest();
    bad_orm_ktx2.materials[0].orm_ktx2_path = Some("../escape_orm.ktx2".to_owned());
    let err = bad_orm_ktx2.validate();
    assert!(matches!(err, Err(EgwError::Parse(_))));

    let mut bad_orm_fallback = sample_manifest();
    bad_orm_fallback.materials[0].orm_fallback_path = Some("/abs/orm.png".to_owned());
    let err = bad_orm_fallback.validate();
    assert!(matches!(err, Err(EgwError::Parse(_))));
}

#[test]
fn validates_material_uv_world_size_range_and_keeps_old_manifests_loading() {
    let mut sized = sample_manifest();
    sized.materials[0].uv_world_size = Some(256.0);
    assert!(sized.validate().is_ok());
    for bad in [0.0, 31.0, 4097.0, f32::NAN, f32::INFINITY, -256.0] {
        let mut m = sample_manifest();
        m.materials[0].uv_world_size = Some(bad);
        assert!(
            matches!(m.validate(), Err(EgwError::OutOfBounds(_))),
            "{bad}"
        );
    }

    let toml = "name = \"grass\"\nfallback_path = \"textures/terrain/grass.tga\"\n";
    let legacy: EgwMaterialRef = toml::from_str(toml).expect("legacy material parses");
    assert_eq!(legacy.uv_world_size, None);
    let sized: EgwMaterialRef =
        toml::from_str(&format!("{toml}uv_world_size = 224.0\n")).expect("sized parses");
    assert_eq!(sized.uv_world_size, Some(224.0));
}

#[test]
fn resolves_tile_layer_surface_flags_with_explicit_material_and_fallback_precedence() {
    const GRASS: u32 = 0x0008_0000;
    const GRAVEL: u32 = 0x0010_0000;
    const SNOW: u32 = 0x0040_0000;

    let mut manifest = sample_manifest();
    manifest.materials = vec![
        EgwMaterialRef {
            name: "grass".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/terrain/grass.tga".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: GRASS,
            uv_world_size: None,
        },
        EgwMaterialRef {
            name: "rock".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/terrain/rock.tga".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: 0,
            uv_world_size: None,
        },
        EgwMaterialRef {
            name: "snow".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/terrain/snow.tga".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: SNOW,
            uv_world_size: None,
        },
    ];
    manifest.tiles[0].material_layers =
        vec!["grass".to_owned(), "rock".to_owned(), "snow".to_owned()];

    // 1. Inherit material surface flags when tile.layer_surface_flags is empty (preserving `0`
    //    for rock so it stays FOOTSTEP_NORMAL).
    manifest.tiles[0].layer_surface_flags.clear();
    assert_eq!(
        manifest.resolve_tile_layer_surface_flags(&manifest.tiles[0]),
        vec![GRASS, 0, SNOW]
    );

    // 2. Explicit tile.layer_surface_flags overrides matching indices (including explicit `0`),
    //    while remaining channels inherit from materials.
    manifest.tiles[0].layer_surface_flags = vec![GRAVEL, 0];
    assert_eq!(
        manifest.resolve_tile_layer_surface_flags(&manifest.tiles[0]),
        vec![GRAVEL, 0, SNOW]
    );

    // 3. When neither tile nor materials declare per-layer flags, returns empty so callers fall
    //    back to `tile.surface_flags`.
    manifest.tiles[0].layer_surface_flags.clear();
    for mat in &mut manifest.materials {
        mat.surface_flags = 0;
    }
    let resolved = manifest.resolve_tile_layer_surface_flags(&manifest.tiles[0]);
    assert!(resolved.is_empty());
}

#[test]
fn skybox_3d_companion_round_trips_and_rejects_invalid_configs() {
    let sky = EgwSkybox3d {
        version: EGW_SKYBOX_3D_FORMAT_VERSION,
        model: "models/ironvalley/vista_mountains.glb".to_owned(),
        scale: 0.0625,
        world_origin: [0.0, 0.0, 0.0],
        portal_origin: [128.0, -64.0, 32.0],
        rotation_deg: [0.0, 90.0, 0.0],
        clip_near: Some(1.0),
        clip_far: Some(16_384.0),
        fog: Some(EgwSkybox3dFog {
            color: [0.55, 0.62, 0.70],
            near: 400.0,
            far: 4_800.0,
        }),
    };
    let toml_text = sky.to_toml_string().expect("serialize .egwsky");
    let parsed = EgwSkybox3d::parse(&toml_text).expect("parse .egwsky");
    assert_eq!(parsed, sky);
    assert_eq!(
        EgwSkybox3d::vfs_path("ironvalley"),
        "maps/ironvalley.egwsky"
    );
    assert_eq!(
        EgwSkybox3d::vfs_path("maps/ironvalley.egw"),
        "maps/ironvalley.egwsky"
    );

    let mut bad = sky.clone();
    bad.scale = 1.5;
    assert!(matches!(bad.validate(), Err(EgwError::OutOfBounds(_))));

    let mut bad_ext = sky.clone();
    bad_ext.model = "models/vista.md3".to_owned();
    assert!(matches!(bad_ext.validate(), Err(EgwError::Parse(_))));

    let mut bad_fog = sky.clone();
    bad_fog.fog = Some(EgwSkybox3dFog {
        color: [0.5, 0.5, 0.5],
        near: 1000.0,
        far: 500.0,
    });
    assert!(matches!(bad_fog.validate(), Err(EgwError::OutOfBounds(_))));

    let mut bad_clip = sky;
    bad_clip.clip_near = Some(200.0);
    bad_clip.clip_far = Some(100.0);
    assert!(matches!(bad_clip.validate(), Err(EgwError::OutOfBounds(_))));
}

#[test]
fn epv1_probe_grid_round_trips_samples_and_rejects_corrupt_inputs() {
    let grid = EgwProbeGrid {
        mins: [0.0, 0.0, 0.0],
        maxs: [256.0, 256.0, 128.0],
        cell_size: [128.0, 128.0, 128.0],
        dims: [2, 2, 1],
        cells: vec![
            EgwProbeCell {
                sky_visibility: 0.0,
                irradiance: [1.0, 0.5, 0.25],
            },
            EgwProbeCell {
                sky_visibility: 1.0,
                irradiance: [0.0, 0.0, 0.0],
            },
            EgwProbeCell {
                sky_visibility: 0.0,
                irradiance: [1.0, 0.5, 0.25],
            },
            EgwProbeCell {
                sky_visibility: 1.0,
                irradiance: [0.0, 0.0, 0.0],
            },
        ],
    };
    assert_eq!(
        EgwProbeGrid::vfs_path("ironvalley"),
        "maps/ironvalley/probes.epv1"
    );
    let encoded = grid.encode_epv1().expect("encode EPV1");
    let decoded = EgwProbeGrid::decode_epv1(&encoded).expect("decode EPV1");
    assert_eq!(decoded, grid);

    // Midpoint between x=64 (sky=0) and x=192 (sky=1) interpolates to ~0.5.
    let mid = decoded.sample(Vec3::new(128.0, 128.0, 64.0));
    assert!((mid.sky_visibility - 0.5).abs() < 1e-5);
    assert!((mid.irradiance[0] - 0.5).abs() < 1e-5);

    // Reject truncated / bad magic / oversized dims without OOM.
    assert!(EgwProbeGrid::decode_epv1(&encoded[..12]).is_err());
    assert!(EgwProbeGrid::decode_epv1(&encoded[..encoded.len() - 4]).is_err());
    let mut bad_magic = encoded.clone();
    bad_magic[0] = b'X';
    assert!(EgwProbeGrid::decode_epv1(&bad_magic).is_err());
    let mut huge = encoded;
    huge[32..36].copy_from_slice(&1024u32.to_le_bytes());
    huge[36..40].copy_from_slice(&1024u32.to_le_bytes());
    huge[40..44].copy_from_slice(&1024u32.to_le_bytes());
    assert!(matches!(
        EgwProbeGrid::decode_epv1(&huge),
        Err(EgwError::LimitExceeded(_))
    ));
}

#[test]
fn ecm1_cutout_mask_round_trips_maps_paths_and_rejects_corrupt_inputs() {
    let mut mask = EgwHeightfieldCutoutMask::new(8, 8).expect("create mask");
    mask.set_cell_cutout(3, 2, true);
    mask.set_cell_cutout(4, 3, true);
    assert_eq!(mask.cutout_cell_count(), 2);
    assert!(!mask.is_empty());
    assert!(mask.is_cell_cutout(3, 2));
    assert!(!mask.is_cell_cutout(0, 0));
    assert!(!mask.is_cell_cutout(99, 99));

    assert_eq!(
        EgwHeightfieldCutoutMask::vfs_path_for_tile("maps/valley/tile_0.ehf"),
        "maps/valley/tile_0.ecm1"
    );

    let encoded = mask.encode_ecm1();
    let decoded = EgwHeightfieldCutoutMask::decode_ecm1(&encoded).expect("decode ECM1");
    assert_eq!(decoded, mask);

    // Reject truncated / bad magic / oversized dims without OOM.
    assert!(EgwHeightfieldCutoutMask::decode_ecm1(&encoded[..8]).is_err());
    assert!(EgwHeightfieldCutoutMask::decode_ecm1(&encoded[..encoded.len() - 1]).is_err());
    let mut bad_magic = encoded.clone();
    bad_magic[0] = b'Z';
    assert!(EgwHeightfieldCutoutMask::decode_ecm1(&bad_magic).is_err());
    let mut huge = encoded;
    huge[8..12].copy_from_slice(&(MAX_EGW_CUTOUT_CELLS_DIM + 1).to_le_bytes());
    assert!(EgwHeightfieldCutoutMask::decode_ecm1(&huge).is_err());
}

#[test]
fn world_bounds_mode_keys_parsing_and_serde_roundtrip() {
    assert_eq!(WORLDSPAWN_BOUNDS_MODE_KEY, "egw_bounds_mode");
    assert_eq!(WORLDSPAWN_BOUNDS_MINS_KEY, "egw_bounds_mins");
    assert_eq!(WORLDSPAWN_BOUNDS_MAXS_KEY, "egw_bounds_maxs");
    assert_eq!(WORLDSPAWN_BOUNDS_RETURN_SECS_KEY, "egw_bounds_return_secs");
    assert_eq!(DEFAULT_SKYBOX_3D_CLIP_NEAR, 1.0);
    assert_eq!(DEFAULT_SKYBOX_3D_CLIP_FAR, 16_384.0);

    assert_eq!(WorldBoundsMode::default(), WorldBoundsMode::ClipWall);
    for (mode, wire, enforces_oob) in [
        (WorldBoundsMode::ClipWall, "clip_wall", false),
        (WorldBoundsMode::OutOfBounds, "out_of_bounds", true),
        (WorldBoundsMode::Both, "both", true),
    ] {
        assert_eq!(mode.as_worldspawn_str(), wire);
        assert_eq!(WorldBoundsMode::parse(wire), Some(mode));
        assert_eq!(
            WorldBoundsMode::parse(&format!("  {}  ", wire.to_ascii_uppercase())),
            Some(mode)
        );
        assert_eq!(mode.enforces_out_of_bounds(), enforces_oob);
    }
    assert_eq!(WorldBoundsMode::parse("invalid"), None);

    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Holder {
        mode: WorldBoundsMode,
    }
    let encoded = toml::to_string(&Holder {
        mode: WorldBoundsMode::OutOfBounds,
    })
    .expect("serialize WorldBoundsMode");
    assert_eq!(encoded.trim(), "mode = \"out_of_bounds\"");
    let decoded: Holder = toml::from_str(&encoded).expect("deserialize WorldBoundsMode");
    assert_eq!(decoded.mode, WorldBoundsMode::OutOfBounds);

    let default_sky = EgwSkybox3d::default();
    assert_eq!(default_sky.version, EGW_SKYBOX_3D_FORMAT_VERSION);
    assert_eq!(default_sky.scale, DEFAULT_EGW_SKYBOX_3D_SCALE);
    assert!(default_sky.validate().is_ok());
}
