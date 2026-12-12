/// Clip map of one brush box with configurable `content_flags` (ET Z-up mins/maxs).
pub(crate) fn box_clip(
    mins: glam::Vec3,
    maxs: glam::Vec3,
    content_flags: u32,
) -> etgold_physics::ClipMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
        BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    let mut planes = vec![BspPlane {
        normal: glam::Vec3::X,
        dist: 0.0,
    }];
    let mut brush_sides = Vec::new();
    for (normal, dist) in [
        (glam::Vec3::X, maxs.x),
        (-glam::Vec3::X, -mins.x),
        (glam::Vec3::Y, maxs.y),
        (-glam::Vec3::Y, -mins.y),
        (glam::Vec3::Z, maxs.z),
        (-glam::Vec3::Z, -mins.z),
    ] {
        brush_sides.push(BspBrushSide {
            plane_num: planes.len() as i32,
            shader_num: 0,
        });
        planes.push(BspPlane { normal, dist });
    }
    let leaf = |cluster: i32, lmins: [i32; 3], lmaxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins: lmins,
        maxs: lmaxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: 1,
    };
    let bsp = etgold_bsp::BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: vec![BspShader {
            name: "textures/common/box".to_owned(),
            surface_flags: 0,
            content_flags: content_flags as i32,
        }],
        planes,
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-4096; 3],
            maxs: [4096; 3],
        }],
        leaves: vec![
            leaf(0, [0, -4096, -4096], [4096; 3]),
            leaf(1, [-4096; 3], [0, 4096, 4096]),
        ],
        leaf_faces: Vec::new(),
        leaf_brushes: vec![0],
        models: vec![BspModel {
            mins: glam::Vec3::splat(-4096.0),
            maxs: glam::Vec3::splat(4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: 1,
        }],
        brushes: vec![BspBrush {
            first_side: 0,
            num_sides: 6,
            shader_num: 0,
        }],
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    etgold_physics::ClipMap::from_bsp(&bsp)
}
