use etgold_bsp::navmesh::{
    EgwNavMesh, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DYNAMIC_GATE, NAV_AREA_JUMP_PAD,
    NAV_AREA_LADDER, NAV_AREA_MINEABLE, NAV_AREA_OUTDOOR, NAV_AREA_PRONE, NAV_AREA_TELEPORT,
    NAV_AREA_WALKABLE, NAV_AREA_WATER,
};
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspMap, EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush,
    EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest, EgwSunLight, LUMP_COUNT, LumpKind,
};
use etgold_physics::{
    CONTENTS_PLAYERCLIP, CONTENTS_SOLID, CONTENTS_WATER, SURF_GRASS, SURF_LADDER, SURF_LANDMINE,
    SURF_METAL, SURF_SKY,
};
use glam::Vec3;

use crate::{
    NavBakeBudget, NavBakeConfig, NavBakeError, NavMeshStats, bake_bsp_navmesh,
    bake_bsp_navmesh_bytes, bake_egw_navmesh, bsp_cache_crc,
};

struct SyntheticBspBuilder {
    entities: String,
    shaders: Vec<(String, i32, i32)>,
    planes: Vec<(Vec3, f32)>,
    brushes: Vec<(i32, i32, i32)>,
    brush_sides: Vec<(i32, i32)>,
    models: Vec<(Vec3, Vec3, i32, i32)>,
}

impl SyntheticBspBuilder {
    fn new() -> Self {
        Self {
            entities: String::new(),
            shaders: Vec::new(),
            planes: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            models: Vec::new(),
        }
    }

    fn add_shader(&mut self, name: &str, surface_flags: u32, content_flags: u32) -> i32 {
        let idx = self.shaders.len() as i32;
        self.shaders
            .push((name.to_owned(), surface_flags as i32, content_flags as i32));
        idx
    }

    fn add_plane(&mut self, normal: Vec3, dist: f32) -> i32 {
        let idx = self.planes.len() as i32;
        self.planes.push((normal, dist));
        idx
    }

    fn add_box_brush(
        &mut self,
        mins: Vec3,
        maxs: Vec3,
        brush_shader: i32,
        side_shaders: [i32; 6],
    ) -> i32 {
        let first_side = self.brush_sides.len() as i32;
        let defs = [
            (Vec3::NEG_X, -mins.x, side_shaders[0]),
            (Vec3::X, maxs.x, side_shaders[1]),
            (Vec3::NEG_Y, -mins.y, side_shaders[2]),
            (Vec3::Y, maxs.y, side_shaders[3]),
            (Vec3::NEG_Z, -mins.z, side_shaders[4]),
            (Vec3::Z, maxs.z, side_shaders[5]),
        ];
        for (n, d, s) in defs {
            let p = self.add_plane(n, d);
            self.brush_sides.push((p, s));
        }
        let brush_idx = self.brushes.len() as i32;
        self.brushes.push((first_side, 6, brush_shader));
        brush_idx
    }

    fn add_model(&mut self, mins: Vec3, maxs: Vec3, first_brush: i32, num_brushes: i32) -> usize {
        let idx = self.models.len();
        self.models.push((mins, maxs, first_brush, num_brushes));
        idx
    }

    fn build_bytes(&self) -> Vec<u8> {
        let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());

        let mut ent_bytes = self.entities.as_bytes().to_vec();
        ent_bytes.push(0);
        lumps[LumpKind::Entities.index()] = ent_bytes;

        let mut shaders_buf = Vec::new();
        for (name, surf, cont) in &self.shaders {
            let bytes = name.as_bytes();
            let copy_len = bytes.len().min(64);
            shaders_buf.extend_from_slice(&bytes[..copy_len]);
            shaders_buf.resize(shaders_buf.len() + (64 - copy_len), 0);
            shaders_buf.extend_from_slice(&surf.to_le_bytes());
            shaders_buf.extend_from_slice(&cont.to_le_bytes());
        }
        lumps[LumpKind::Shaders.index()] = shaders_buf;

        let mut planes_buf = Vec::new();
        for (n, d) in &self.planes {
            planes_buf.extend_from_slice(&n.x.to_le_bytes());
            planes_buf.extend_from_slice(&n.y.to_le_bytes());
            planes_buf.extend_from_slice(&n.z.to_le_bytes());
            planes_buf.extend_from_slice(&d.to_le_bytes());
        }
        lumps[LumpKind::Planes.index()] = planes_buf;

        let mut models_buf = Vec::new();
        for (mins, maxs, first_brush, num_brushes) in &self.models {
            for v in [mins.x, mins.y, mins.z, maxs.x, maxs.y, maxs.z] {
                models_buf.extend_from_slice(&v.to_le_bytes());
            }
            models_buf.extend_from_slice(&0_i32.to_le_bytes()); // first_face
            models_buf.extend_from_slice(&0_i32.to_le_bytes()); // num_faces
            models_buf.extend_from_slice(&first_brush.to_le_bytes());
            models_buf.extend_from_slice(&num_brushes.to_le_bytes());
        }
        lumps[LumpKind::Models.index()] = models_buf;

        let mut brushes_buf = Vec::new();
        for (first_side, num_sides, shader_num) in &self.brushes {
            brushes_buf.extend_from_slice(&first_side.to_le_bytes());
            brushes_buf.extend_from_slice(&num_sides.to_le_bytes());
            brushes_buf.extend_from_slice(&shader_num.to_le_bytes());
        }
        lumps[LumpKind::Brushes.index()] = brushes_buf;

        let mut sides_buf = Vec::new();
        for (plane_num, shader_num) in &self.brush_sides {
            sides_buf.extend_from_slice(&plane_num.to_le_bytes());
            sides_buf.extend_from_slice(&shader_num.to_le_bytes());
        }
        lumps[LumpKind::BrushSides.index()] = sides_buf;

        let mut out = Vec::new();
        out.extend_from_slice(&BSP_MAGIC);
        out.extend_from_slice(&BSP_VERSION.to_le_bytes());
        let dir_start = out.len();
        out.resize(dir_start + LUMP_COUNT * 8, 0);
        for kind in LumpKind::ALL {
            let payload = &lumps[kind.index()];
            let offset = out.len() as i32;
            let length = payload.len() as i32;
            let entry_off = dir_start + kind.index() * 8;
            out[entry_off..entry_off + 4].copy_from_slice(&offset.to_le_bytes());
            out[entry_off + 4..entry_off + 8].copy_from_slice(&length.to_le_bytes());
            out.extend_from_slice(payload);
        }
        out
    }
}

fn build_feature_rich_synthetic_bsp() -> Vec<u8> {
    let mut b = SyntheticBspBuilder::new();
    let s_stone = b.add_shader("textures/test/stone", 0, CONTENTS_SOLID);
    let s_grass = b.add_shader(
        "textures/test/grass",
        SURF_GRASS | SURF_LANDMINE,
        CONTENTS_SOLID,
    );
    let s_metal = b.add_shader("textures/test/metal", SURF_METAL, CONTENTS_SOLID);
    let s_sky = b.add_shader("textures/test/sky", SURF_SKY, CONTENTS_SOLID);
    let s_water = b.add_shader("textures/test/water", 0, CONTENTS_WATER);
    let s_ladder = b.add_shader("textures/common/ladder", SURF_LADDER, CONTENTS_PLAYERCLIP);

    // Worldspawn (*0) brushes:
    // 1. Outdoor mineable grass floor: x in [0..512], y in [0..512], z in [-32..0].
    b.add_box_brush(
        Vec3::new(0.0, 0.0, -32.0),
        Vec3::new(512.0, 512.0, 0.0),
        s_grass,
        [s_grass; 6],
    );
    // 2. Indoor stone floor: x in [512..1024], y in [0..512], z in [-32..0].
    b.add_box_brush(
        Vec3::new(512.0, 0.0, -32.0),
        Vec3::new(1024.0, 512.0, 0.0),
        s_stone,
        [s_stone; 6],
    );
    // 3. Skybox ceiling over outdoor half (z in [320..352]).
    b.add_box_brush(
        Vec3::new(0.0, 0.0, 320.0),
        Vec3::new(512.0, 512.0, 352.0),
        s_sky,
        [s_sky; 6],
    );
    // 4. Solid stone roof over indoor half (z in [192..224]).
    b.add_box_brush(
        Vec3::new(512.0, 0.0, 192.0),
        Vec3::new(1024.0, 512.0, 224.0),
        s_stone,
        [s_stone; 6],
    );
    // 5. Crouch tunnel roof (headroom = 56u: z in [56..88], x in [576..704], y in [64..192]).
    b.add_box_brush(
        Vec3::new(576.0, 64.0, 56.0),
        Vec3::new(704.0, 192.0, 88.0),
        s_metal,
        [s_metal; 6],
    );
    // 6. Prone crawl tunnel roof (headroom = 44u: z in [44..76], x in [768..896], y in [64..192]).
    b.add_box_brush(
        Vec3::new(768.0, 64.0, 44.0),
        Vec3::new(896.0, 192.0, 76.0),
        s_metal,
        [s_metal; 6],
    );
    // 7. Impassable ultra-low roof (headroom = 28u: z in [28..60], x in [768..896], y in [320..448]).
    b.add_box_brush(
        Vec3::new(768.0, 320.0, 28.0),
        Vec3::new(896.0, 448.0, 60.0),
        s_metal,
        [s_metal; 6],
    );
    // 8. Shallow water pool on outdoor floor: x in [64..192], y in [320..448], z in [-16..24].
    b.add_box_brush(
        Vec3::new(64.0, 320.0, -16.0),
        Vec3::new(192.0, 448.0, 24.0),
        s_water,
        [s_water; 6],
    );
    // 9. Staircase ascending +X along y in [256..352]: 3 steps of 16u each (z=16, 32, 48).
    b.add_box_brush(
        Vec3::new(256.0, 256.0, 0.0),
        Vec3::new(288.0, 352.0, 16.0),
        s_stone,
        [s_stone; 6],
    );
    b.add_box_brush(
        Vec3::new(288.0, 256.0, 0.0),
        Vec3::new(320.0, 352.0, 32.0),
        s_stone,
        [s_stone; 6],
    );
    b.add_box_brush(
        Vec3::new(320.0, 256.0, 0.0),
        Vec3::new(384.0, 352.0, 48.0),
        s_stone,
        [s_stone; 6],
    );
    // 10. Ladder tower + climbable -X ladder face: x in [384..480], y in [64..160], z in [0..128].
    b.add_box_brush(
        Vec3::new(384.0, 64.0, 0.0),
        Vec3::new(480.0, 160.0, 128.0),
        s_stone,
        [s_ladder, s_stone, s_stone, s_stone, s_stone, s_stone],
    );

    let world_brush_count = b.brushes.len() as i32;
    b.add_model(
        Vec3::new(0.0, 0.0, -32.0),
        Vec3::new(1024.0, 512.0, 352.0),
        0,
        world_brush_count,
    );

    // Inline model *1: func_door at x in [504..520], y in [224..288], z in [0..96].
    let m1_first = b.brushes.len() as i32;
    b.add_box_brush(
        Vec3::new(504.0, 224.0, 0.0),
        Vec3::new(520.0, 288.0, 96.0),
        s_metal,
        [s_metal; 6],
    );
    b.add_model(
        Vec3::new(504.0, 224.0, 0.0),
        Vec3::new(520.0, 288.0, 96.0),
        m1_first,
        1,
    );

    // Inline model *2: func_constructible elevated bridge deck at x in [192..320], y in [384..480], z in [64..80].
    let m2_first = b.brushes.len() as i32;
    b.add_box_brush(
        Vec3::new(192.0, 384.0, 64.0),
        Vec3::new(320.0, 480.0, 80.0),
        s_stone,
        [s_stone; 6],
    );
    b.add_model(
        Vec3::new(192.0, 384.0, 64.0),
        Vec3::new(320.0, 480.0, 80.0),
        m2_first,
        1,
    );

    // Inline model *3: func_explosive barricade at x in [608..672], y in [256..320], z in [0..64].
    let m3_first = b.brushes.len() as i32;
    b.add_box_brush(
        Vec3::new(608.0, 256.0, 0.0),
        Vec3::new(672.0, 320.0, 64.0),
        s_metal,
        [s_metal; 6],
    );
    b.add_model(
        Vec3::new(608.0, 256.0, 0.0),
        Vec3::new(672.0, 320.0, 64.0),
        m3_first,
        1,
    );

    b.entities = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"info_player_deathmatch\"\n\"origin\" \"64 64 24\"\n}\n",
        "{\n\"classname\" \"func_door\"\n\"model\" \"*1\"\n}\n",
        "{\n\"classname\" \"func_constructible\"\n\"model\" \"*2\"\n}\n",
        "{\n\"classname\" \"func_explosive\"\n\"model\" \"*3\"\n}\n",
        "{\n\"classname\" \"trigger_push\"\n\"origin\" \"128 128 8\"\n\"target\" \"pad_dst\"\n}\n",
        "{\n\"classname\" \"target_position\"\n\"targetname\" \"pad_dst\"\n\
         \"origin\" \"432 112 136\"\n}\n",
        "{\n\"classname\" \"trigger_teleport\"\n\"origin\" \"200 128 8\"\n\
         \"target\" \"tele_dst\"\n}\n",
        "{\n\"classname\" \"misc_teleporter_dest\"\n\"targetname\" \"tele_dst\"\n\
         \"origin\" \"960 256 8\"\n}\n",
    )
    .to_owned();

    b.build_bytes()
}

#[test]
fn bakes_ibsp_v47_with_all_area_flags_gates_offmesh_links_and_determinism() {
    let raw = build_feature_rich_synthetic_bsp();
    let cfg = NavBakeConfig::for_bsp();

    let mesh_a = bake_bsp_navmesh_bytes(&raw, &cfg).expect("bake BSP navmesh A");
    let mesh_b = bake_bsp_navmesh_bytes(&raw, &cfg).expect("bake BSP navmesh B");

    let bytes_a = mesh_a.encode().expect("encode A");
    let bytes_b = mesh_b.encode().expect("encode B");
    assert_eq!(bytes_a, bytes_b, "IBSP bake must be byte-deterministic");
    assert_eq!(bsp_cache_crc(&raw), bsp_cache_crc(&raw));

    let decoded = EgwNavMesh::decode(&bytes_a).expect("decode round-trip");
    let stats = NavMeshStats::from_mesh(&decoded);
    assert!(stats.poly_count > 10, "expected polygons, got {stats:?}");

    // Outdoor mineable grass polygon vs indoor non-outdoor stone polygon.
    let (out_ref, _, _) = decoded
        .find_nearest_poly(Vec3::new(96.0, 96.0, 0.0), 48.0)
        .expect("outdoor grass poly");
    let (_, out_poly) = decoded.get_poly(out_ref).expect("out poly");
    assert_ne!(out_poly.area_flags & NAV_AREA_WALKABLE, 0);
    assert_ne!(
        out_poly.area_flags & NAV_AREA_OUTDOOR,
        0,
        "outdoor courtyard under SURF_SKY must set NAV_AREA_OUTDOOR"
    );
    assert_ne!(
        out_poly.area_flags & NAV_AREA_MINEABLE,
        0,
        "soft grass/landmine surface must set NAV_AREA_MINEABLE"
    );

    let (in_ref, _, _) = decoded
        .find_nearest_poly(Vec3::new(960.0, 256.0, 0.0), 48.0)
        .expect("indoor stone poly");
    let (_, in_poly) = decoded.get_poly(in_ref).expect("in poly");
    assert_eq!(
        in_poly.area_flags & NAV_AREA_OUTDOOR,
        0,
        "indoor room under stone roof must not set NAV_AREA_OUTDOOR"
    );
    assert_eq!(
        in_poly.area_flags & NAV_AREA_MINEABLE,
        0,
        "solid stone floor must not set NAV_AREA_MINEABLE"
    );

    // Crouch tunnel (56u) vs prone crawl tunnel (44u) vs impassable gap (28u).
    let (crouch_ref, _, _) = decoded
        .find_nearest_poly(Vec3::new(640.0, 128.0, 0.0), 32.0)
        .expect("crouch tunnel poly");
    let (_, crouch_poly) = decoded.get_poly(crouch_ref).expect("crouch poly");
    assert_ne!(crouch_poly.area_flags & NAV_AREA_CROUCH, 0);
    assert_eq!(crouch_poly.area_flags & NAV_AREA_PRONE, 0);

    let (prone_ref, _, _) = decoded
        .find_nearest_poly(Vec3::new(832.0, 128.0, 0.0), 32.0)
        .expect("prone crawl poly");
    let (_, prone_poly) = decoded.get_poly(prone_ref).expect("prone poly");
    assert_ne!(prone_poly.area_flags & NAV_AREA_PRONE, 0);
    assert_eq!(prone_poly.area_flags & NAV_AREA_CROUCH, 0);

    let blocked = decoded.find_nearest_poly(Vec3::new(832.0, 384.0, 0.0), 24.0);
    assert!(blocked.is_none(), "28u ceiling gap must be impassable");

    // Water crossing tagged NAV_AREA_WATER and NOT NAV_AREA_MINEABLE.
    let (water_ref, _, _) = decoded
        .find_nearest_poly(Vec3::new(128.0, 384.0, 0.0), 32.0)
        .expect("water crossing poly");
    let (_, water_poly) = decoded.get_poly(water_ref).expect("water poly");
    assert_ne!(water_poly.area_flags & NAV_AREA_WATER, 0);
    assert_eq!(water_poly.area_flags & NAV_AREA_MINEABLE, 0);

    // Staircase produces stair-tagged polygons.
    assert!(
        stats.stair_polys > 0 || stats.stair_links > 0,
        "staircase should produce NAV_AREA_STAIR metadata"
    );

    // Dynamic inline model gates (*1 door, *2 constructible bridge deck, *3 explosive barricade).
    let door_polys = decoded.polys_for_dynamic_gate(1);
    assert!(
        !door_polys.is_empty(),
        "func_door *1 must tag doorway polys"
    );
    let (_, door_poly) = decoded.get_poly(door_polys[0]).expect("door poly");
    assert_ne!(door_poly.area_flags & NAV_AREA_DOORWAY, 0);
    assert_ne!(door_poly.area_flags & NAV_AREA_DYNAMIC_GATE, 0);

    let bridge_polys = decoded.polys_for_dynamic_gate(2);
    assert!(
        !bridge_polys.is_empty(),
        "func_constructible *2 bridge deck must bake tagged deck polys"
    );
    let (_, bridge_poly) = decoded.get_poly(bridge_polys[0]).expect("bridge poly");
    assert!((bridge_poly.center.z - 80.0).abs() < 6.0);

    let barricade_polys = decoded.polys_for_dynamic_gate(3);
    assert!(
        !barricade_polys.is_empty(),
        "func_explosive *3 must tag intersecting barricade polys"
    );

    // Off-mesh links: ladder, jump pad, teleporter, doorway threshold.
    assert!(
        decoded
            .offmesh_links
            .iter()
            .any(|l| (l.area_flags & NAV_AREA_LADDER) != 0 && l.bidirectional),
        "must emit bidirectional SURF_LADDER off-mesh link"
    );
    assert!(
        decoded
            .offmesh_links
            .iter()
            .any(|l| (l.area_flags & NAV_AREA_JUMP_PAD) != 0 && !l.bidirectional),
        "must emit one-way trigger_push NAV_AREA_JUMP_PAD link"
    );
    assert!(
        decoded
            .offmesh_links
            .iter()
            .any(|l| (l.area_flags & NAV_AREA_TELEPORT) != 0 && !l.bidirectional),
        "must emit one-way trigger_teleport NAV_AREA_TELEPORT link"
    );
    assert!(
        decoded
            .offmesh_links
            .iter()
            .any(|l| (l.area_flags & NAV_AREA_DOORWAY) != 0
                && l.bidirectional
                && l.dynamic_gate_id() == Some(1)),
        "must emit bidirectional doorway threshold off-mesh link for func_door *1"
    );
    assert!(stats.distinct_dynamic_gates >= 3);
    assert!(stats.ladder_links >= 1);
    assert!(stats.jump_pad_links >= 1);
    assert!(stats.teleport_links >= 1);
    assert!(stats.doorway_links >= 1);
}

#[test]
fn enforces_strict_column_span_poly_budgets_and_rejects_corrupt_bsps() {
    let err = bake_bsp_navmesh_bytes(b"NOT_A_BSP", &NavBakeConfig::for_bsp())
        .expect_err("corrupt BSP must error cleanly");
    assert!(matches!(err, NavBakeError::InvalidInput(_)));

    let bad_cfg = NavBakeConfig {
        agent_prone_height: 60.0,
        agent_crouch_height: 48.0,
        ..NavBakeConfig::default()
    };
    assert!(matches!(
        bad_cfg.validate(),
        Err(NavBakeError::InvalidConfig(_))
    ));

    // Tight caps on a valid BSP must never OOM/panic and must respect max_total_polys.
    let raw = build_feature_rich_synthetic_bsp();
    let bsp = BspMap::parse(&raw).expect("parse");
    let tight = NavBakeConfig {
        budget: NavBakeBudget {
            max_total_columns: 64,
            max_total_spans: 32,
            max_total_polys: 8,
            max_bake_time_ms: 0,
        },
        ..NavBakeConfig::for_bsp()
    };
    let mesh = bake_bsp_navmesh(&bsp, "", &tight).expect("bounded bake succeeds");
    assert!(mesh.total_polys() <= 8);
    assert!(mesh.validate().is_ok());
}

fn roof_fixture() -> (EgwManifest, Vec<EgwHeightfieldTileData>) {
    let tiles = vec![EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 256.0,
        resolution: 3,
        min_z: -16.0,
        max_z: 16.0,
        height_path: "maps/smoke/t0.ehf".to_owned(),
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
    let roof = EgwCollisionBrush {
        mins: [64.0, 64.0, 44.0],
        maxs: [192.0, 192.0, 76.0],
        contents: CONTENTS_SOLID,
        planes: vec![
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -64.0,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: 192.0,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -64.0,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: 192.0,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -44.0,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: 76.0,
                surface_flags: 0,
            },
        ],
    };
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "smoke".to_owned(),
        world_mins: [0.0, 0.0, -32.0],
        world_maxs: [256.0, 256.0, 128.0],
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
        collision_brushes: vec![roof],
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
fn egw_baker_remains_working_directly_from_etgold_nav() {
    let (manifest, heightfields) = roof_fixture();
    let mesh = bake_egw_navmesh(&manifest, &heightfields, &NavBakeConfig::default())
        .expect("bake EGW navmesh");
    let (prone_ref, _, _) = mesh
        .find_nearest_poly(Vec3::new(128.0, 128.0, 0.0), 32.0)
        .expect("prone poly under 44u roof");
    let (_, poly) = mesh.get_poly(prone_ref).expect("poly");
    assert_ne!(poly.area_flags & NAV_AREA_PRONE, 0);
}

#[test]
fn step_links_land_on_the_roof_instead_of_passing_through_it() {
    let (mut manifest, heightfields) = roof_fixture();
    // Raise the western half of the roof by 36u. The next column east has
    // two possible destinations, the lower roof and the room beneath it.
    let mut step = manifest.collision_brushes[0].clone();
    step.maxs[0] = 120.0;
    step.planes[1].dist = step.maxs[0];
    step.maxs[2] = 112.0;
    step.planes[5].dist = step.maxs[2];
    manifest.collision_brushes.push(step);
    let mesh = bake_egw_navmesh(&manifest, &heightfields, &NavBakeConfig::default()).unwrap();
    let mut found_step = false;
    for link in &mesh.offmesh_links {
        if link.start.z > 110.0
            && (128.0..192.0).contains(&link.end.x)
            && (64.0..192.0).contains(&link.end.y)
        {
            assert!((link.end.z - 76.0).abs() < 1.0, "{link:?}");
            found_step = true;
        }
    }
    assert!(found_step, "expected a usable link down to the lower roof");
}
