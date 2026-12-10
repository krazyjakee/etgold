//! Wolfenstein: Enemy Territory IBSP v47 parser, Bezier patch tessellation, and PVS visibility.
//!
//! This crate is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **Z-up `f32`**
//! coordinates (`glam::Vec3`) across all lumps, tessellated curved patches, and spatial queries.

pub mod egw;
pub mod entity;
pub mod error;
pub mod navmesh;
pub mod parser;
pub mod patch;
pub mod types;

pub use egw::{
    DEFAULT_EGW_SKYBOX_3D_SCALE, DEFAULT_SKYBOX_3D_CLIP_FAR, DEFAULT_SKYBOX_3D_CLIP_NEAR,
    ECM_MAGIC, ECM_VERSION, EGW_FORMAT_VERSION, EGW_HARD_COORD_BOUND, EGW_RECOMMENDED_COORD_BOUND,
    EGW_SKYBOX_3D_FORMAT_VERSION, EGW_SURFACE_FORMAT_VERSION, EHF_MAGIC, EPV_MAGIC, EPV_VERSION,
    EgwBrushFace, EgwBrushPlane, EgwBspPrefab, EgwCollisionBrush, EgwCommandMap, EgwError,
    EgwGrassLayer, EgwHeightfieldCutoutMask, EgwHeightfieldTile, EgwHeightfieldTileData,
    EgwInlineBrushFace, EgwInlineModel, EgwInstance, EgwLodEntry, EgwManifest, EgwMaterialRef,
    EgwPortalArea, EgwProbeCell, EgwProbeGrid, EgwProbeVolume, EgwSkybox3d, EgwSkybox3dFog,
    EgwSunLight, EgwSurfaceTable, EgwTerritoryRegion, MAX_EGW_BRUSHES, MAX_EGW_CUTOUT_CELLS_DIM,
    MAX_EGW_GRASS_LAYERS, MAX_EGW_INLINE_MODELS, MAX_EGW_INSTANCES, MAX_EGW_LODS_PER_INSTANCE,
    MAX_EGW_MANIFEST_BYTES, MAX_EGW_MATERIAL_LAYERS_PER_TILE, MAX_EGW_PLANES_PER_BRUSH,
    MAX_EGW_PORTAL_AREAS, MAX_EGW_PREFABS, MAX_EGW_PROBE_CELLS, MAX_EGW_SHADER_NAME_LEN,
    MAX_EGW_SKYBOX_3D_BYTES, MAX_EGW_SURFACE_BYTES, MAX_EGW_SURFACE_FACES, MAX_EGW_TERRITORIES,
    MAX_EGW_TILE_RESOLUTION, MAX_EGW_TILES, WORLDSPAWN_BOUNDS_MAXS_KEY, WORLDSPAWN_BOUNDS_MINS_KEY,
    WORLDSPAWN_BOUNDS_MODE_KEY, WORLDSPAWN_BOUNDS_RETURN_SECS_KEY, WorldBoundsMode,
};
pub use egw::{
    EGWBIN_MAGIC, EGWBIN_VERSION, EgwBinarySidecar, MAX_EGWBIN_BYTES, MAX_EGWBIN_STRING_BYTES,
};
pub use entity::{BspEntity, parse_entities, parse_vec3};
pub use error::BspError;
pub use navmesh::{
    ENAV_FORMAT_VERSION, ENAV_MAGIC, EgwNavMesh, MAX_NAV_BYTES, MAX_NAV_LINKS_PER_TILE,
    MAX_NAV_OFFMESH_LINKS, MAX_NAV_POLYS_PER_TILE, MAX_NAV_TILES, MAX_NAV_VERTS_PER_POLY,
    MAX_NAV_VERTS_PER_TILE, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DROP,
    NAV_AREA_DYNAMIC_GATE, NAV_AREA_GATE_ID_MASK, NAV_AREA_GATE_ID_SHIFT, NAV_AREA_JUMP_PAD,
    NAV_AREA_KNOWN_MASK, NAV_AREA_LADDER, NAV_AREA_MINEABLE, NAV_AREA_OUTDOOR, NAV_AREA_PRONE,
    NAV_AREA_ROAD_VEHICLE, NAV_AREA_STAIR, NAV_AREA_TELEPORT, NAV_AREA_WALKABLE, NAV_AREA_WATER,
    NavLink, NavMeshError, NavOffMeshLink, NavPoly, NavPolyRef, NavTile, aabb_distance_squared,
    closest_point_on_poly, nav_area_gate_id, nav_area_with_gate_id,
};
pub use parser::BspMap;
pub use patch::{
    DEFAULT_PATCH_SUBDIVISIONS, TessellatedPatch, TessellatedVertex, adaptive_patch_levels,
    tessellate_patch, tessellate_patch_adaptive,
};
pub use types::{
    BSP_HEADER_SIZE, BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspDrawVert, BspFace, BspFog,
    BspHeader, BspLeaf, BspLightmap, BspModel, BspNode, BspPlane, BspShader, BspVisData,
    DEFAULT_LIGHTGRID_SIZE, FaceType, LIGHTMAP_BYTES, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH, LUMP_COUNT,
    LightGrid, LightGridCell, LightGridSample, LumpDirEntry, LumpKind, SubmodelInfo, strides,
};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use etgold_vfs::{Vfs, VfsConfig};
    use glam::{Vec2, Vec3};

    use super::*;

    /// Helper builder for synthesizing valid or intentionally corrupted IBSP v47 binary payloads.
    struct SyntheticBspBuilder {
        magic: [u8; 4],
        version: i32,
        lumps: [Vec<u8>; LUMP_COUNT],
    }

    impl SyntheticBspBuilder {
        fn new() -> Self {
            Self {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: std::array::from_fn(|_| Vec::new()),
            }
        }

        fn set_lump(&mut self, kind: LumpKind, bytes: Vec<u8>) {
            self.lumps[kind.index()] = bytes;
        }

        fn build(&self) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(&self.magic);
            out.extend_from_slice(&self.version.to_le_bytes());

            // Reserve space for 17 lump directory entries.
            let dir_start = out.len();
            out.resize(dir_start + LUMP_COUNT * 8, 0);

            for kind in LumpKind::ALL {
                let payload = &self.lumps[kind.index()];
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

    fn write_fixed_str(buf: &mut Vec<u8>, s: &str, len: usize) {
        let bytes = s.as_bytes();
        let copy_len = bytes.len().min(len);
        buf.extend_from_slice(&bytes[..copy_len]);
        buf.resize(buf.len() + (len - copy_len), 0);
    }

    fn push_vec3(buf: &mut Vec<u8>, v: Vec3) {
        buf.extend_from_slice(&v.x.to_le_bytes());
        buf.extend_from_slice(&v.y.to_le_bytes());
        buf.extend_from_slice(&v.z.to_le_bytes());
    }

    fn push_vec2(buf: &mut Vec<u8>, v: Vec2) {
        buf.extend_from_slice(&v.x.to_le_bytes());
        buf.extend_from_slice(&v.y.to_le_bytes());
    }

    fn push_ivec3(buf: &mut Vec<u8>, v: [i32; 3]) {
        for c in v {
            buf.extend_from_slice(&c.to_le_bytes());
        }
    }

    fn build_full_synthetic_bsp() -> Vec<u8> {
        let mut b = SyntheticBspBuilder::new();

        // 0: Entities (including trailing NUL, comment, worldspawn with gridsize, inline model entity)
        let entities_text = concat!(
            "// synthetic test map\n",
            "{\n",
            "\"classname\" \"worldspawn\"\n",
            "\"gridsize\" \"64 64 128\"\n",
            "\"message\" \"Test Oasis\"\n",
            "}\n",
            "{\n",
            "\"classname\" \"func_door\"\n",
            "\"model\" \"*1\"\n",
            "\"origin\" \"10 20 30\"\n",
            "\"angles\" \"0 90 0\"\n",
            "}\n",
            "{\n",
            "\"classname\" \"info_player_deathmatch\"\n",
            "\"origin\" \"-32 0 16\"\n",
            "\"angle\" \"180\"\n",
            "}\n\0"
        );
        b.set_lump(LumpKind::Entities, entities_text.as_bytes().to_vec());

        // 1: Shaders (2 entries, 72 bytes each)
        let mut shaders = Vec::new();
        write_fixed_str(&mut shaders, "textures/common/caulk", 64);
        shaders.extend_from_slice(&0x80_i32.to_le_bytes());
        shaders.extend_from_slice(&0x01_i32.to_le_bytes());
        write_fixed_str(&mut shaders, "textures/oasis/sand", 64);
        shaders.extend_from_slice(&0x00_i32.to_le_bytes());
        shaders.extend_from_slice(&0x01_i32.to_le_bytes());
        b.set_lump(LumpKind::Shaders, shaders);

        // 2: Planes (1 splitting plane at x = 0: normal = +X, dist = 0)
        let mut planes = Vec::new();
        push_vec3(&mut planes, Vec3::X);
        planes.extend_from_slice(&0.0_f32.to_le_bytes());
        b.set_lump(LumpKind::Planes, planes);

        // 3: Nodes (1 root node splitting x >= 0 -> leaf 0 (-1), x < 0 -> leaf 1 (-2))
        let mut nodes = Vec::new();
        nodes.extend_from_slice(&0_i32.to_le_bytes()); // plane 0
        nodes.extend_from_slice(&(-1_i32).to_le_bytes()); // child[0] = leaf 0
        nodes.extend_from_slice(&(-2_i32).to_le_bytes()); // child[1] = leaf 1
        push_ivec3(&mut nodes, [-64, -64, 0]);
        push_ivec3(&mut nodes, [64, 64, 128]);
        b.set_lump(LumpKind::Nodes, nodes);

        // 4: Leaves (2 leaves: cluster 0 on +X side, cluster 1 on -X side)
        let mut leaves = Vec::new();
        // Leaf 0
        leaves.extend_from_slice(&0_i32.to_le_bytes()); // cluster 0
        leaves.extend_from_slice(&0_i32.to_le_bytes()); // area 0
        push_ivec3(&mut leaves, [0, -64, 0]);
        push_ivec3(&mut leaves, [64, 64, 128]);
        leaves.extend_from_slice(&0_i32.to_le_bytes()); // first_leaf_face
        leaves.extend_from_slice(&1_i32.to_le_bytes()); // num_leaf_faces
        leaves.extend_from_slice(&0_i32.to_le_bytes()); // first_leaf_brush
        leaves.extend_from_slice(&1_i32.to_le_bytes()); // num_leaf_brushes
        // Leaf 1
        leaves.extend_from_slice(&1_i32.to_le_bytes()); // cluster 1
        leaves.extend_from_slice(&0_i32.to_le_bytes()); // area 0
        push_ivec3(&mut leaves, [-64, -64, 0]);
        push_ivec3(&mut leaves, [0, 64, 128]);
        leaves.extend_from_slice(&1_i32.to_le_bytes()); // first_leaf_face
        leaves.extend_from_slice(&1_i32.to_le_bytes()); // num_leaf_faces
        leaves.extend_from_slice(&0_i32.to_le_bytes()); // first_leaf_brush
        leaves.extend_from_slice(&1_i32.to_le_bytes()); // num_leaf_brushes
        b.set_lump(LumpKind::Leaves, leaves);

        // 5: LeafFaces
        let mut leaf_faces = Vec::new();
        leaf_faces.extend_from_slice(&0_i32.to_le_bytes());
        leaf_faces.extend_from_slice(&1_i32.to_le_bytes());
        b.set_lump(LumpKind::LeafFaces, leaf_faces);

        // 6: LeafBrushes
        b.set_lump(LumpKind::LeafBrushes, 0_i32.to_le_bytes().to_vec());

        // 7: Models (*0 worldspawn with 2 faces, *1 inline brush model with 1 face)
        let mut models = Vec::new();
        // Model 0: bounds [-64..64, -64..64, 0..128] -> grid 3x3x2 = 18 cells at [64,64,128]
        push_vec3(&mut models, Vec3::new(-64.0, -64.0, 0.0));
        push_vec3(&mut models, Vec3::new(64.0, 64.0, 128.0));
        models.extend_from_slice(&0_i32.to_le_bytes()); // first_face
        models.extend_from_slice(&2_i32.to_le_bytes()); // num_faces
        models.extend_from_slice(&0_i32.to_le_bytes()); // first_brush
        models.extend_from_slice(&1_i32.to_le_bytes()); // num_brushes
        // Model 1: inline brush model *1
        push_vec3(&mut models, Vec3::new(0.0, 0.0, 0.0));
        push_vec3(&mut models, Vec3::new(16.0, 32.0, 64.0));
        models.extend_from_slice(&2_i32.to_le_bytes()); // first_face
        models.extend_from_slice(&1_i32.to_le_bytes()); // num_faces
        models.extend_from_slice(&0_i32.to_le_bytes()); // first_brush
        models.extend_from_slice(&0_i32.to_le_bytes()); // num_brushes
        b.set_lump(LumpKind::Models, models);

        // 8: Brushes (1 brush)
        let mut brushes = Vec::new();
        brushes.extend_from_slice(&0_i32.to_le_bytes()); // first_side
        brushes.extend_from_slice(&1_i32.to_le_bytes()); // num_sides
        brushes.extend_from_slice(&0_i32.to_le_bytes()); // shader_num
        b.set_lump(LumpKind::Brushes, brushes);

        // 9: BrushSides (1 brush side, 8 bytes)
        let mut brush_sides = Vec::new();
        brush_sides.extend_from_slice(&0_i32.to_le_bytes()); // plane_num
        brush_sides.extend_from_slice(&0_i32.to_le_bytes()); // shader_num
        b.set_lump(LumpKind::BrushSides, brush_sides);

        // 10: DrawVerts (3 verts for triangle + 9 verts for a 3x3 Bezier patch = 12 verts)
        let mut draw_verts = Vec::new();
        let tri = [
            (Vec3::new(0.0, 0.0, 0.0), Vec2::new(0.0, 0.0)),
            (Vec3::new(64.0, 0.0, 0.0), Vec2::new(1.0, 0.0)),
            (Vec3::new(0.0, 64.0, 0.0), Vec2::new(0.0, 1.0)),
        ];
        for (pos, uv) in tri {
            push_vec3(&mut draw_verts, pos);
            push_vec2(&mut draw_verts, uv);
            push_vec2(&mut draw_verts, uv);
            push_vec3(&mut draw_verts, Vec3::Z);
            draw_verts.extend_from_slice(&[255, 255, 255, 255]);
        }
        // 3x3 curved patch control points (indices 3..12)
        for r in 0..3 {
            for c in 0..3 {
                let x = (c as f32) * 32.0;
                let y = (r as f32) * 32.0;
                let z = if c == 1 { 16.0 } else { 0.0 };
                push_vec3(&mut draw_verts, Vec3::new(x, y, z));
                push_vec2(&mut draw_verts, Vec2::new(c as f32 * 0.5, r as f32 * 0.5));
                push_vec2(&mut draw_verts, Vec2::new(c as f32 * 0.25, r as f32 * 0.25));
                push_vec3(&mut draw_verts, Vec3::Z);
                draw_verts.extend_from_slice(&[200, 180, 160, 255]);
            }
        }
        b.set_lump(LumpKind::DrawVerts, draw_verts);

        // 11: DrawIndexes (3 indices for planar face)
        let mut draw_indexes = Vec::new();
        for idx in [0_i32, 1, 2] {
            draw_indexes.extend_from_slice(&idx.to_le_bytes());
        }
        b.set_lump(LumpKind::DrawIndexes, draw_indexes);

        // 12: Fogs (1 fog volume, 72 bytes)
        let mut fogs = Vec::new();
        write_fixed_str(&mut fogs, "textures/skies/sd_siwafog", 64);
        fogs.extend_from_slice(&0_i32.to_le_bytes());
        fogs.extend_from_slice(&(-1_i32).to_le_bytes());
        b.set_lump(LumpKind::Fogs, fogs);

        // 13: Faces (3 faces: Planar, Patch, Mesh/Foliage)
        let mut faces = Vec::new();
        let push_face = |buf: &mut Vec<u8>,
                         shader_num: i32,
                         face_type: i32,
                         first_vert: i32,
                         num_verts: i32,
                         first_index: i32,
                         num_indexes: i32,
                         pw: i32,
                         ph: i32| {
            buf.extend_from_slice(&shader_num.to_le_bytes());
            buf.extend_from_slice(&0_i32.to_le_bytes()); // fog_num
            buf.extend_from_slice(&face_type.to_le_bytes());
            buf.extend_from_slice(&first_vert.to_le_bytes());
            buf.extend_from_slice(&num_verts.to_le_bytes());
            buf.extend_from_slice(&first_index.to_le_bytes());
            buf.extend_from_slice(&num_indexes.to_le_bytes());
            buf.extend_from_slice(&0_i32.to_le_bytes()); // lightmap_num
            buf.extend_from_slice(&0_i32.to_le_bytes()); // lightmap_x
            buf.extend_from_slice(&0_i32.to_le_bytes()); // lightmap_y
            buf.extend_from_slice(&128_i32.to_le_bytes()); // lightmap_width
            buf.extend_from_slice(&128_i32.to_le_bytes()); // lightmap_height
            push_vec3(buf, Vec3::ZERO); // lightmap_origin
            push_vec3(buf, Vec3::X); // lightmap_vecs[0]
            push_vec3(buf, Vec3::Y); // lightmap_vecs[1]
            push_vec3(buf, Vec3::Z); // lightmap_vecs[2]
            buf.extend_from_slice(&pw.to_le_bytes());
            buf.extend_from_slice(&ph.to_le_bytes());
        };
        push_face(&mut faces, 1, 1, 0, 3, 0, 3, 0, 0); // face 0: Planar (worldspawn)
        push_face(&mut faces, 1, 2, 3, 9, 0, 0, 3, 3); // face 1: Patch 3x3 (worldspawn)
        push_face(&mut faces, 0, 5, 0, 3, 0, 3, 0, 0); // face 2: Foliage (inline *1)
        b.set_lump(LumpKind::Faces, faces);

        // 14: Lightmaps (1 slab = 49152 bytes filled with RGB(12, 34, 56))
        let mut lm = Vec::with_capacity(LIGHTMAP_BYTES);
        for _ in 0..(LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT) {
            lm.extend_from_slice(&[12, 34, 56]);
        }
        b.set_lump(LumpKind::Lightmaps, lm);

        // 15: LightGrid (3x3x2 = 18 cells)
        let mut lg = Vec::with_capacity(18 * strides::LIGHT_GRID);
        for _ in 0..18 {
            // ambient=(64, 128, 255), directed=(255, 128, 0), lat=0, lng=0 (+Z)
            lg.extend_from_slice(&[64, 128, 255, 255, 128, 0, 0, 0]);
        }
        b.set_lump(LumpKind::LightGrid, lg);

        // 16: VisData (2 clusters, vec_size = 1 byte each)
        // Cluster 0 sees {0, 1} = 0b0000_0011; Cluster 1 sees only {1} = 0b0000_0010.
        let mut vis = Vec::new();
        vis.extend_from_slice(&2_i32.to_le_bytes()); // num_vecs
        vis.extend_from_slice(&1_i32.to_le_bytes()); // vec_size
        vis.push(0b0000_0011);
        vis.push(0b0000_0010);
        b.set_lump(LumpKind::VisData, vis);

        b.build()
    }

    #[test]
    fn parses_all_17_lumps_and_queries_from_synthetic_ibsp_v47() {
        let raw = build_full_synthetic_bsp();
        let bsp = BspMap::parse(&raw).expect("synthetic IBSP v47 must parse");

        assert_eq!(bsp.header.magic, BSP_MAGIC);
        assert_eq!(bsp.header.version, BSP_VERSION);

        // Lump 0: Entities
        assert_eq!(bsp.entities.len(), 3);
        let ws = bsp.worldspawn().expect("worldspawn present");
        assert_eq!(ws.get("message"), Some("Test Oasis"));
        assert_eq!(ws.get_vec3("gridsize"), Some(Vec3::new(64.0, 64.0, 128.0)));

        let door = &bsp.entities[1];
        assert_eq!(door.classname(), Some("func_door"));
        assert_eq!(door.model(), Some("*1"));
        assert_eq!(door.inline_model_index(), Some(1));
        assert_eq!(door.origin(), Some(Vec3::new(10.0, 20.0, 30.0)));
        assert_eq!(door.angles(), Some(Vec3::new(0.0, 90.0, 0.0)));

        let spawn = &bsp.entities[2];
        assert_eq!(spawn.origin(), Some(Vec3::new(-32.0, 0.0, 16.0)));
        assert_eq!(spawn.angles(), Some(Vec3::new(0.0, 180.0, 0.0)));

        // Lumps 1..15 counts and values
        assert_eq!(bsp.shaders.len(), 2);
        assert_eq!(bsp.shaders[0].name, "textures/common/caulk");
        assert_eq!(bsp.shaders[0].surface_flags, 0x80);
        assert_eq!(bsp.shaders[1].name, "textures/oasis/sand");
        assert_eq!(bsp.planes.len(), 1);
        assert_eq!(bsp.nodes.len(), 1);
        assert_eq!(bsp.leaves.len(), 2);
        assert_eq!(bsp.leaf_faces, vec![0, 1]);
        assert_eq!(bsp.leaf_brushes, vec![0]);
        assert_eq!(bsp.models.len(), 2);
        assert_eq!(bsp.brushes.len(), 1);
        assert_eq!(bsp.brush_sides.len(), 1);
        assert_eq!(bsp.draw_verts.len(), 12);
        assert_eq!(bsp.draw_indexes, vec![0, 1, 2]);
        assert_eq!(bsp.fogs.len(), 1);
        assert_eq!(bsp.fogs[0].shader, "textures/skies/sd_siwafog");
        assert_eq!(bsp.faces.len(), 3);
        assert_eq!(bsp.faces[0].face_type, FaceType::Planar);
        assert_eq!(bsp.faces[1].face_type, FaceType::Patch);
        assert_eq!(bsp.faces[2].face_type, FaceType::Foliage);

        // Lightmaps
        assert_eq!(bsp.lightmaps.len(), 1);
        assert_eq!(bsp.lightmaps[0].pixel(0, 0), Some([12, 34, 56]));
        assert_eq!(bsp.lightmaps[0].pixel(127, 127), Some([12, 34, 56]));
        assert_eq!(bsp.lightmaps[0].pixel(128, 0), None);

        // LightGrid dimensions & sampling
        assert_eq!(bsp.light_grid.bounds, [3, 3, 2]);
        assert_eq!(bsp.light_grid.cells.len(), 18);
        let sample = bsp.sample_lightgrid(Vec3::new(10.0, -5.0, 64.0));
        assert!((sample.ambient.x - 64.0 / 255.0).abs() < 1e-4);
        assert!((sample.ambient.y - 128.0 / 255.0).abs() < 1e-4);
        assert!((sample.ambient.z - 1.0).abs() < 1e-4);
        assert!((sample.directed.x - 1.0).abs() < 1e-4);
        assert!((sample.direction - Vec3::Z).length() < 1e-5);

        // Submodel extraction (*0 vs *1)
        let ws_model = bsp.worldspawn_model().expect("worldspawn model");
        assert!(ws_model.is_worldspawn);
        assert_eq!(ws_model.face_range, 0..2);
        assert_eq!(bsp.model_faces(0).map(<[BspFace]>::len), Some(2));
        let inline = bsp.inline_models();
        assert_eq!(inline.len(), 1);
        assert_eq!(inline[0].index, 1);
        assert!(!inline[0].is_worldspawn);
        assert_eq!(inline[0].face_range, 2..3);
        assert_eq!(bsp.model_faces(1).map(<[BspFace]>::len), Some(1));
        assert!(bsp.model_faces(99).is_none());

        // BSP tree traversal & PVS bitvector queries
        assert_eq!(bsp.find_leaf(Vec3::new(10.0, 0.0, 32.0)), 0);
        assert_eq!(bsp.point_cluster(Vec3::new(10.0, 0.0, 32.0)), 0);
        assert_eq!(bsp.find_leaf(Vec3::new(-10.0, 0.0, 32.0)), 1);
        assert_eq!(bsp.point_cluster(Vec3::new(-10.0, 0.0, 32.0)), 1);

        assert!(bsp.is_cluster_visible(0, 0));
        assert!(bsp.is_cluster_visible(0, 1));
        assert!(!bsp.is_cluster_visible(1, 0));
        assert!(bsp.is_cluster_visible(1, 1));
        // Outside-world (-1) is always visible.
        assert!(bsp.is_cluster_visible(-1, 0));
        assert!(bsp.is_cluster_visible(1, -1));

        // Tessellate Patch face directly from map
        let patch = bsp
            .tessellate_face(1, DEFAULT_PATCH_SUBDIVISIONS)
            .expect("patch face tessellates");
        assert_eq!(patch.grid_width, 7);
        assert_eq!(patch.grid_height, 7);
        assert_eq!(patch.vertices.len(), 49);
        assert_eq!(patch.indices.len(), 6 * 6 * 6);
    }

    #[test]
    fn rejects_corrupt_and_truncated_inputs_without_panicking() {
        // Truncated header
        let err = BspMap::parse(&[0_u8; 32]).expect_err("short header must error");
        assert!(matches!(err, BspError::TruncatedHeader { .. }));

        // Bad magic
        let mut b = SyntheticBspBuilder::new();
        b.magic = *b"RBSP";
        let err = BspMap::parse(&b.build()).expect_err("wrong magic must error");
        assert!(matches!(err, BspError::InvalidMagic { .. }));

        // Unsupported version (e.g. Q3A v46)
        let mut b = SyntheticBspBuilder::new();
        b.version = 46;
        let err = BspMap::parse(&b.build()).expect_err("v46 must error");
        assert!(matches!(
            err,
            BspError::UnsupportedVersion {
                found: 46,
                expected: 47
            }
        ));

        // Out-of-bounds lump directory entry
        let mut raw = SyntheticBspBuilder::new().build();
        // Corrupt Shaders lump offset to exceed file length.
        let shader_dir = 8 + LumpKind::Shaders.index() * 8;
        raw[shader_dir..shader_dir + 4].copy_from_slice(&999_999_i32.to_le_bytes());
        raw[shader_dir + 4..shader_dir + 8].copy_from_slice(&72_i32.to_le_bytes());
        let err = BspMap::parse(&raw).expect_err("oob lump must error");
        assert!(matches!(
            err,
            BspError::InvalidLumpBounds {
                lump: LumpKind::Shaders,
                ..
            }
        ));

        // Negative lump offset
        let mut raw = SyntheticBspBuilder::new().build();
        let plane_dir = 8 + LumpKind::Planes.index() * 8;
        raw[plane_dir..plane_dir + 4].copy_from_slice(&(-16_i32).to_le_bytes());
        let err = BspMap::parse(&raw).expect_err("negative offset must error");
        assert!(matches!(
            err,
            BspError::InvalidLumpBounds {
                lump: LumpKind::Planes,
                ..
            }
        ));

        // Non-divisible stride
        let mut b = SyntheticBspBuilder::new();
        b.set_lump(LumpKind::Planes, vec![0_u8; 17]);
        let err = BspMap::parse(&b.build()).expect_err("bad stride must error");
        assert!(matches!(
            err,
            BspError::InvalidLumpStride {
                lump: LumpKind::Planes,
                length: 17,
                stride: 16
            }
        ));

        // Truncated VisData payload
        let mut b = SyntheticBspBuilder::new();
        let mut bad_vis = Vec::new();
        bad_vis.extend_from_slice(&10_i32.to_le_bytes());
        bad_vis.extend_from_slice(&4_i32.to_le_bytes());
        bad_vis.extend_from_slice(&[0_u8; 12]); // needs 40 bytes, only 12 present
        b.set_lump(LumpKind::VisData, bad_vis);
        let err = BspMap::parse(&b.build()).expect_err("truncated visdata must error");
        assert!(matches!(err, BspError::InvalidVisData { .. }));

        // Malformed entity block
        let mut b = SyntheticBspBuilder::new();
        b.set_lump(
            LumpKind::Entities,
            b"{ \"classname\" \"worldspawn\"".to_vec(),
        );
        let err = BspMap::parse(&b.build()).expect_err("unterminated entity must error");
        assert!(matches!(err, BspError::EntityParse { .. }));
    }

    #[test]
    fn rejects_hostile_node_trees_and_overlapping_ranges() {
        let node_lump = |children: &[[i32; 2]]| {
            let mut nodes = Vec::new();
            for pair in children {
                nodes.extend_from_slice(&0_i32.to_le_bytes());
                nodes.extend_from_slice(&pair[0].to_le_bytes());
                nodes.extend_from_slice(&pair[1].to_le_bytes());
                push_ivec3(&mut nodes, [0, 0, 0]);
                push_ivec3(&mut nodes, [0, 0, 0]);
            }
            nodes
        };
        let parse_nodes = |children: &[[i32; 2]]| {
            let mut b = SyntheticBspBuilder::new();
            b.set_lump(LumpKind::Nodes, node_lump(children));
            BspMap::parse(&b.build())
        };

        // Cycle (stack overflow in recursive collision traces), shared subtree (exponential
        // walks), out-of-range child, and a chain far deeper than any compiled map.
        let deep: Vec<[i32; 2]> = (0..2000).map(|i| [-1, i + 1]).chain([[-1, -1]]).collect();
        for hostile in [
            vec![[0, -1]],
            vec![[1, -1], [0, -1]],
            vec![[1, 1], [-1, -1]],
            vec![[5, -1]],
            deep,
        ] {
            let err =
                parse_nodes(hostile.as_slice()).expect_err("hostile node tree must be rejected");
            assert!(matches!(err, BspError::InvalidStructure { .. }), "{err}");
        }
        // A proper pre-order tree still parses.
        parse_nodes(&[[1, 2], [-1, -2], [-3, -4]]).expect("pre-order tree parses");

        // 10k leaves all referencing the same 10k-brush range: 100M copied indices from ~520 KB.
        let mut b = SyntheticBspBuilder::new();
        let mut leaves = Vec::new();
        for _ in 0..10_000 {
            for v in [0_i32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 10_000] {
                leaves.extend_from_slice(&v.to_le_bytes());
            }
        }
        b.set_lump(LumpKind::Leaves, leaves);
        b.set_lump(LumpKind::LeafBrushes, vec![0_u8; 10_000 * 4]);
        let err = BspMap::parse(&b.build()).expect_err("overlapping ranges must be rejected");
        assert!(matches!(err, BspError::InvalidStructure { .. }), "{err}");
    }

    #[test]
    fn tessellates_multi_subpatch_bezier_with_smooth_normals_and_attributes() {
        // 5x3 control grid (2x1 sub-patches) curved smoothly along X in an arch.
        let width = 5;
        let height = 3;
        let mut ctrl = Vec::with_capacity(width * height);
        for r in 0..height {
            for c in 0..width {
                let x = (c as f32) * 16.0;
                let y = (r as f32) * 16.0;
                // Parabolic arch peaking at c == 2
                let dx = (c as f32) - 2.0;
                let z = 32.0 - 8.0 * dx * dx;
                ctrl.push(BspDrawVert {
                    position: Vec3::new(x, y, z),
                    uv0: Vec2::new((c as f32) / 4.0, (r as f32) / 2.0),
                    uv1: Vec2::new((c as f32) / 8.0, (r as f32) / 4.0),
                    normal: Vec3::Z,
                    color: [255, 128, 64, 255],
                });
            }
        }

        let sub = DEFAULT_PATCH_SUBDIVISIONS;
        let mesh = tessellate_patch(&ctrl, width, height, sub).expect("5x3 patch must tessellate");

        // 2x1 sub-patches with sub=6 -> (2*6+1) x (1*6+1) = 13 x 7 = 91 verts
        assert_eq!(mesh.grid_width, 13);
        assert_eq!(mesh.grid_height, 7);
        assert_eq!(mesh.vertices.len(), 13 * 7);
        assert_eq!(mesh.indices.len(), 12 * 6 * 6);

        // Verify vertex indices are in-bounds and normals/tangents are orthonormal.
        for &idx in &mesh.indices {
            assert!((idx as usize) < mesh.vertices.len());
        }
        for v in &mesh.vertices {
            assert!((v.normal.length() - 1.0).abs() < 1e-4);
            assert!(v.normal.z > 0.0, "arch normal should point upward (+Z)");
            let t = Vec3::new(v.tangent.x, v.tangent.y, v.tangent.z);
            assert!((t.length() - 1.0).abs() < 1e-4);
            assert!(t.dot(v.normal).abs() < 1e-4);
            assert!(v.tangent.w == 1.0 || v.tangent.w == -1.0);
            assert_eq!(v.color, [255, 128, 64, 255]);
        }

        // Corners match exact control point positions and UVs.
        let first = mesh.vertices[0];
        assert!((first.position - ctrl[0].position).length() < 1e-5);
        assert!((first.uv0 - Vec2::new(0.0, 0.0)).length() < 1e-5);
        let last = *mesh.vertices.last().expect("non-empty");
        assert!((last.position - ctrl[width * height - 1].position).length() < 1e-5);
        assert!((last.uv0 - Vec2::new(1.0, 1.0)).length() < 1e-5);

        // Reject invalid patch dimensions / subdivisions.
        assert!(tessellate_patch(&ctrl, 4, 3, sub).is_err());
        assert!(tessellate_patch(&ctrl, width, height, 0).is_err());
    }

    fn local_et_dir() -> Option<PathBuf> {
        std::env::var_os("ETGOLD_ET_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("etlegacy")))
    }

    #[test]
    fn loads_local_oasis_bsp_via_vfs_if_present() {
        let Some(base_dir) = local_et_dir() else {
            return;
        };
        let pak0 = base_dir.join("etmain/pak0.pk3");
        if !pak0.is_file() {
            return;
        }

        let vfs =
            Vfs::mount(VfsConfig::new(base_dir, "", "etmain")).expect("mount local etlegacy VFS");
        let bsp = BspMap::load_from_vfs(&vfs, "oasis").expect("parse maps/oasis.bsp");

        assert_eq!(bsp.header.version, BSP_VERSION);
        assert!(bsp.worldspawn().is_some());
        assert!(!bsp.shaders.is_empty());
        assert!(!bsp.planes.is_empty());
        assert!(!bsp.nodes.is_empty());
        assert!(!bsp.leaves.is_empty());
        assert!(!bsp.models.is_empty());
        assert!(!bsp.faces.is_empty());
        assert!(!bsp.vis_data.is_empty());
        assert!(!bsp.light_grid.is_empty());

        // Verify every Patch face in oasis.bsp tessellates cleanly.
        let mut patch_count = 0;
        for (i, face) in bsp.faces.iter().enumerate() {
            if face.face_type == FaceType::Patch {
                let mesh = bsp
                    .tessellate_face(i, DEFAULT_PATCH_SUBDIVISIONS)
                    .expect("oasis patch must tessellate");
                assert!(!mesh.vertices.is_empty());
                assert!(!mesh.indices.is_empty());
                patch_count += 1;
            }
        }
        assert!(patch_count > 0);
    }
}
