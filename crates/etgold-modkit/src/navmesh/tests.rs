use std::collections::{BTreeSet, VecDeque};

use etgold_bsp::navmesh::{EgwNavMesh, NAV_AREA_CROUCH, NAV_AREA_LADDER};
use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwManifest, EgwSunLight,
};
use etgold_physics::{CONTENTS_SOLID, SURF_LADDER};
use glam::Vec3;

use super::{NavBakeConfig, bake_navmesh};

fn axis_box_brush(
    mins: [f32; 3],
    maxs: [f32; 3],
    contents: u32,
    face_flags: [u32; 6],
) -> EgwCollisionBrush {
    let planes = vec![
        EgwBrushPlane {
            normal: [-1.0, 0.0, 0.0],
            dist: -mins[0],
            surface_flags: face_flags[0],
        },
        EgwBrushPlane {
            normal: [1.0, 0.0, 0.0],
            dist: maxs[0],
            surface_flags: face_flags[1],
        },
        EgwBrushPlane {
            normal: [0.0, -1.0, 0.0],
            dist: -mins[1],
            surface_flags: face_flags[2],
        },
        EgwBrushPlane {
            normal: [0.0, 1.0, 0.0],
            dist: maxs[1],
            surface_flags: face_flags[3],
        },
        EgwBrushPlane {
            normal: [0.0, 0.0, -1.0],
            dist: -mins[2],
            surface_flags: face_flags[4],
        },
        EgwBrushPlane {
            normal: [0.0, 0.0, 1.0],
            dist: maxs[2],
            surface_flags: face_flags[5],
        },
    ];
    EgwCollisionBrush {
        mins,
        maxs,
        contents,
        planes,
    }
}

fn ramp_brush_pos_x(x: [f32; 2], y: [f32; 2], z: [f32; 2]) -> EgwCollisionBrush {
    let [x0, x1] = x;
    let [y0, y1] = y;
    let [z0, z1] = z;
    let rise = z1 - z0;
    let run = x1 - x0;
    let top_n = Vec3::new(-rise, 0.0, run).normalize();
    let top_d = top_n.dot(Vec3::new(x0, y0, z0));
    EgwCollisionBrush {
        mins: [x0, y0, z0.min(z1) - 16.0],
        maxs: [x1, y1, z0.max(z1)],
        contents: CONTENTS_SOLID,
        planes: vec![
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -x0,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: x1,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -y0,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: y1,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -(z0.min(z1) - 16.0),
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: z0.max(z1),
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: top_n.to_array(),
                dist: top_d,
                surface_flags: 0,
            },
        ],
    }
}

fn synthetic_2x2_world() -> (EgwManifest, Vec<EgwHeightfieldTileData>) {
    let mut tiles = Vec::new();
    let mut heightfields = Vec::new();
    for ty in 0..2 {
        for tx in 0..2 {
            tiles.push(EgwHeightfieldTile {
                origin_xy: [tx as f32 * 512.0, ty as f32 * 512.0],
                tile_size: 512.0,
                resolution: 5,
                min_z: -32.0,
                max_z: 32.0,
                height_path: format!("maps/test_nav/tile_{tx}_{ty}.ehf"),
                splat_path: None,
                surface_flags: 0,
                material_layers: Vec::new(),
                layer_surface_flags: Vec::new(),
            });
            heightfields.push(EgwHeightfieldTileData {
                width: 5,
                height: 5,
                min_z: -32.0,
                max_z: 32.0,
                samples: vec![32768; 25],
            });
        }
    }

    let obstacle = axis_box_brush(
        [128.0, 128.0, 0.0],
        [256.0, 256.0, 128.0],
        CONTENTS_SOLID,
        [0; 6],
    );
    let ramp = ramp_brush_pos_x([288.0, 448.0], [256.0, 384.0], [0.0, 96.0]);
    let bridge_deck = axis_box_brush(
        [448.0, 256.0, 80.0],
        [704.0, 384.0, 96.0],
        CONTENTS_SOLID,
        [0; 6],
    );
    let ladder_tower = axis_box_brush(
        [704.0, 640.0, 0.0],
        [832.0, 768.0, 128.0],
        CONTENTS_SOLID,
        [SURF_LADDER, 0, 0, 0, 0, 0],
    );

    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "test_nav".to_owned(),
        world_mins: [0.0, 0.0, -64.0],
        world_maxs: [1024.0, 1024.0, 256.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: String::new(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles,
        instances: Vec::new(),
        collision_brushes: vec![obstacle, ramp, bridge_deck, ladder_tower],
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };

    (manifest, heightfields)
}

#[test]
fn compiled_heightfields_use_manifest_order_and_first_case_insensitive_match() {
    let (manifest, mut heights) = synthetic_2x2_world();
    heights[0].samples[0] = 42;
    let mut files: Vec<_> = manifest
        .tiles
        .iter()
        .zip(&heights)
        .map(|(tile, data)| (tile.height_path.to_ascii_uppercase(), data.encode_ehf()))
        .rev()
        .collect();
    files.push((manifest.tiles[0].height_path.clone(), Vec::new()));
    let decoded = super::decode_compiled_heightfields(&manifest, &files, str::to_owned).unwrap();
    assert_eq!(decoded, heights);
}

#[test]
fn bakes_2x2_world_with_cross_tile_links_obstacles_bridge_ladder_and_determinism() {
    let (manifest, heightfields) = synthetic_2x2_world();
    let config = NavBakeConfig::default();

    let mesh_a = bake_navmesh(&manifest, &heightfields, &config).expect("bake navmesh A");
    let mesh_b = bake_navmesh(&manifest, &heightfields, &config).expect("bake navmesh B");

    let bytes_a = mesh_a.encode().expect("encode A");
    let bytes_b = mesh_b.encode().expect("encode B");
    assert_eq!(bytes_a, bytes_b, "baked .egwnav must be byte-deterministic");

    let decoded = EgwNavMesh::decode(&bytes_a).expect("decode round-trip");
    assert_eq!(decoded.grid_dims, [2, 2]);
    assert_eq!(decoded.tiles.len(), 4);
    assert!(decoded.total_polys() > 4);

    let (start_ref, _, _) = decoded
        .find_nearest_poly(Vec3::new(64.0, 64.0, 0.0), 48.0)
        .expect("start poly on tile (0,0)");
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    visited.insert(start_ref);
    queue.push_back(start_ref);
    let mut cross_tile_edges = 0usize;
    while let Some(cur) = queue.pop_front() {
        for link in decoded.poly_links(cur) {
            if link.target.tile_idx != cur.tile_idx {
                cross_tile_edges += 1;
            }
            if visited.insert(link.target) {
                queue.push_back(link.target);
            }
        }
    }
    assert!(cross_tile_edges > 0, "must emit cross-tile portal links");
    let reached_tiles: BTreeSet<u16> = visited.iter().map(|r| r.tile_idx).collect();
    assert_eq!(
        reached_tiles.len(),
        4,
        "all 4 tiles must be graph-connected"
    );

    let near_inside = decoded.find_nearest_poly(Vec3::new(192.0, 192.0, 0.0), 48.0);
    assert!(
        near_inside.is_none(),
        "solid obstacle interior at z=0 must not have walkable ground"
    );

    let (near_obs_ref, _, _) = decoded
        .find_nearest_poly(Vec3::new(96.0, 192.0, 0.0), 48.0)
        .expect("poly beside obstacle");
    let (open_ref, _, _) = decoded
        .find_nearest_poly(Vec3::new(256.0, 768.0, 0.0), 48.0)
        .expect("poly in open field");
    let (_, near_obs_poly) = decoded.get_poly(near_obs_ref).expect("near obs poly");
    let (_, open_poly) = decoded.get_poly(open_ref).expect("open poly");
    assert!(
        open_poly.clearance_radius > near_obs_poly.clearance_radius,
        "open field clearance ({}) should exceed obstacle-adjacent clearance ({})",
        open_poly.clearance_radius,
        near_obs_poly.clearance_radius
    );

    let (deck_ref, deck_pt, _) = decoded
        .find_nearest_poly(Vec3::new(576.0, 320.0, 96.0), 32.0)
        .expect("walkable bridge deck at z=96");
    assert!((deck_pt.z - 96.0).abs() < 4.0);
    let (_, under_pt, _) = decoded
        .find_nearest_poly(Vec3::new(576.0, 320.0, 0.0), 32.0)
        .expect("walkable ground underneath bridge at z=0");
    assert!(under_pt.z.abs() < 4.0);
    assert!(
        visited.contains(&deck_ref),
        "elevated bridge deck must be reachable from ground via walkable ramp"
    );

    let ladder = decoded
        .offmesh_links
        .iter()
        .find(|l| (l.area_flags & NAV_AREA_LADDER) != 0)
        .expect("SURF_LADDER face must emit a ladder off-mesh link");
    assert!(ladder.bidirectional);
    assert!(ladder.end.z > ladder.start.z + 64.0);
    assert!(ladder.start_poly.is_some());
    assert!(ladder.end_poly.is_some());
}

#[test]
fn crouch_tunnel_sets_crouch_flag_and_rejects_impassable_low_ceiling() {
    let tiles = vec![EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 512.0,
        resolution: 3,
        min_z: -16.0,
        max_z: 16.0,
        height_path: "maps/crouch/t0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    }];
    let heightfields = vec![EgwHeightfieldTileData {
        width: 3,
        height: 3,
        min_z: -16.0,
        max_z: 16.0,
        samples: vec![32768; 9],
    }];

    let crouch_roof = axis_box_brush(
        [64.0, 64.0, 56.0],
        [192.0, 192.0, 88.0],
        CONTENTS_SOLID,
        [0; 6],
    );
    let blocked_roof = axis_box_brush(
        [320.0, 64.0, 32.0],
        [448.0, 192.0, 64.0],
        CONTENTS_SOLID,
        [0; 6],
    );

    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "crouch_test".to_owned(),
        world_mins: [0.0, 0.0, -32.0],
        world_maxs: [512.0, 512.0, 128.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: String::new(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles,
        instances: Vec::new(),
        collision_brushes: vec![crouch_roof, blocked_roof],
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };

    let mesh = bake_navmesh(&manifest, &heightfields, &NavBakeConfig::default())
        .expect("bake crouch world");

    let (crouch_ref, crouch_pt, _) = mesh
        .find_nearest_poly(Vec3::new(128.0, 128.0, 0.0), 24.0)
        .expect("crouch tunnel must be walkable");
    assert!(crouch_pt.z.abs() < 4.0);
    let (_, crouch_poly) = mesh.get_poly(crouch_ref).expect("crouch poly");
    assert_ne!(crouch_poly.area_flags & NAV_AREA_CROUCH, 0);

    let blocked = mesh.find_nearest_poly(Vec3::new(384.0, 128.0, 0.0), 24.0);
    assert!(blocked.is_none(), "32u low gap must be rejected");
}

#[test]
fn bakes_bridge_objective_span_over_water_and_preserves_lane_clearance() {
    use etgold_bsp::navmesh::NAV_AREA_ROAD_VEHICLE;
    use etgold_physics::CONTENTS_WATER;

    let tiles = vec![EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 1024.0,
        resolution: 5,
        min_z: -64.0,
        max_z: 64.0,
        height_path: "maps/bridge_obj/t0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    }];
    let heightfields = vec![EgwHeightfieldTileData {
        width: 5,
        height: 5,
        min_z: -64.0,
        max_z: 64.0,
        samples: vec![0; 25], // riverbed at z = -64
    }];
    let water = axis_box_brush(
        [0.0, 0.0, -64.0],
        [1024.0, 1024.0, 16.0],
        CONTENTS_WATER,
        [0; 6],
    );
    // 256u-wide bridge span (3+ 64u cells clear between parapets) authored as an `egw_objective`.
    let entity_string = r#"{
"classname" "egw_objective"
"objective_id" "test_bridge"
"effect" "bridge"
"origin" "512 512 96"
"angle" "0"
"solid_boxes" "-384 -160 -32 384 160 0;-384 160 -32 384 192 48;-384 -192 -32 384 -160 48"
}"#
    .to_owned();
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "bridge_obj".to_owned(),
        world_mins: [0.0, 0.0, -64.0],
        world_maxs: [1024.0, 1024.0, 256.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string,
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles,
        instances: Vec::new(),
        collision_brushes: vec![water],
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    let config = NavBakeConfig {
        cell_size: 64.0,
        ..NavBakeConfig::default()
    };
    let mesh = bake_navmesh(&manifest, &heightfields, &config).expect("bake bridge objective");
    let (deck_ref, deck_pt, _) = mesh
        .find_nearest_poly(Vec3::new(512.0, 512.0, 96.0), 48.0)
        .expect("bridge objective deck must be baked into navmesh");
    assert!(
        (deck_pt.z - 96.0).abs() < 4.0,
        "expected bridge deck at z=96, got {deck_pt:?}"
    );
    let (_, deck_poly) = mesh.get_poly(deck_ref).expect("deck poly");
    assert!(
        deck_poly.clearance_radius >= 80.0,
        "bridge center lane clearance must not be crushed by parapet-edge cells, got {}",
        deck_poly.clearance_radius
    );
    assert_ne!(
        deck_poly.area_flags & NAV_AREA_ROAD_VEHICLE,
        0,
        "vehicle-wide bridge deck must receive NAV_AREA_ROAD_VEHICLE"
    );
}

#[test]
fn bake_bsp_nav_file_writes_and_validates_egwnav() {
    use std::fs;

    use etgold_bsp::{BSP_MAGIC, BSP_VERSION, LUMP_COUNT, LumpKind};
    use etgold_physics::SURF_SKY;

    use super::bake_bsp_nav_file;

    // Minimal valid IBSP v47 with a walkable stone floor and skybox ceiling.
    let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());
    lumps[LumpKind::Entities.index()] = b"{\"classname\" \"worldspawn\"}\0".to_vec();

    let mut shaders = Vec::new();
    for (name, surf, cont) in [
        ("textures/test/floor", 0_i32, CONTENTS_SOLID as i32),
        ("textures/test/sky", SURF_SKY as i32, CONTENTS_SOLID as i32),
    ] {
        let b = name.as_bytes();
        shaders.extend_from_slice(b);
        shaders.resize(shaders.len() + (64 - b.len()), 0);
        shaders.extend_from_slice(&surf.to_le_bytes());
        shaders.extend_from_slice(&cont.to_le_bytes());
    }
    lumps[LumpKind::Shaders.index()] = shaders;

    let mut planes = Vec::new();
    let mut sides = Vec::new();
    let mut brushes = Vec::new();
    let mut push_box = |mins: Vec3, maxs: Vec3, shader: i32| {
        let first_side = (sides.len() / 8) as i32;
        for (n, d) in [
            (Vec3::NEG_X, -mins.x),
            (Vec3::X, maxs.x),
            (Vec3::NEG_Y, -mins.y),
            (Vec3::Y, maxs.y),
            (Vec3::NEG_Z, -mins.z),
            (Vec3::Z, maxs.z),
        ] {
            let p_idx = (planes.len() / 16) as i32;
            planes.extend_from_slice(&n.x.to_le_bytes());
            planes.extend_from_slice(&n.y.to_le_bytes());
            planes.extend_from_slice(&n.z.to_le_bytes());
            planes.extend_from_slice(&d.to_le_bytes());
            sides.extend_from_slice(&p_idx.to_le_bytes());
            sides.extend_from_slice(&shader.to_le_bytes());
        }
        brushes.extend_from_slice(&first_side.to_le_bytes());
        brushes.extend_from_slice(&6_i32.to_le_bytes());
        brushes.extend_from_slice(&shader.to_le_bytes());
    };
    push_box(Vec3::new(0.0, 0.0, -32.0), Vec3::new(256.0, 256.0, 0.0), 0);
    push_box(
        Vec3::new(0.0, 0.0, 192.0),
        Vec3::new(256.0, 256.0, 224.0),
        1,
    );
    lumps[LumpKind::Planes.index()] = planes;
    lumps[LumpKind::BrushSides.index()] = sides;
    lumps[LumpKind::Brushes.index()] = brushes;

    let mut models = Vec::new();
    for v in [0.0_f32, 0.0, -32.0, 256.0, 256.0, 224.0] {
        models.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0_i32, 0, 0, 2] {
        models.extend_from_slice(&v.to_le_bytes());
    }
    lumps[LumpKind::Models.index()] = models;

    let mut raw = Vec::new();
    raw.extend_from_slice(&BSP_MAGIC);
    raw.extend_from_slice(&BSP_VERSION.to_le_bytes());
    let dir_start = raw.len();
    raw.resize(dir_start + LUMP_COUNT * 8, 0);
    for kind in LumpKind::ALL {
        let payload = &lumps[kind.index()];
        let off = raw.len() as i32;
        let len = payload.len() as i32;
        let pos = dir_start + kind.index() * 8;
        raw[pos..pos + 4].copy_from_slice(&off.to_le_bytes());
        raw[pos + 4..pos + 8].copy_from_slice(&len.to_le_bytes());
        raw.extend_from_slice(payload);
    }

    let tmp_dir =
        std::env::temp_dir().join(format!("etgold_modkit_bake_bsp_nav_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).expect("create temp dir");
    let bsp_path = tmp_dir.join("mini_test.bsp");
    fs::write(&bsp_path, &raw).expect("write temp bsp");

    let (report, stats) =
        bake_bsp_nav_file(&bsp_path, None, &NavBakeConfig::for_bsp()).expect("bake bsp nav file");
    assert_eq!(report.map_name, "mini_test");
    assert_eq!(report.out_path, tmp_dir.join("mini_test.egwnav"));
    assert!(report.poly_count > 0);
    assert!(stats.outdoor_polys > 0);

    let written = fs::read(&report.out_path).expect("read written egwnav");
    let decoded = EgwNavMesh::decode(&written).expect("decode written egwnav");
    assert_eq!(decoded.total_polys(), report.poly_count);

    let _ = fs::remove_dir_all(&tmp_dir);
}
