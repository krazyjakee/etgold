mod collision;
mod movement;

use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspDrawVert, BspFace, BspHeader, BspLeaf,
    BspMap, BspModel, BspNode, BspPlane, BspShader, BspVisData, FaceType, LUMP_COUNT, LightGrid,
    LumpDirEntry,
};
use glam::{Vec2, Vec3};

use super::{CONTENTS_SOLID, ClipMap, SURF_METAL};

/// Ergonomic builder for constructing synthetic `BspMap` collision worlds in unit tests.
struct TestBspBuilder {
    shaders: Vec<BspShader>,
    planes: Vec<BspPlane>,
    brushes: Vec<BspBrush>,
    brush_sides: Vec<BspBrushSide>,
    draw_verts: Vec<BspDrawVert>,
    faces: Vec<BspFace>,
    world_brushes: Vec<i32>,
    world_faces: Vec<i32>,
    inline_models: Vec<BspModel>,
}

impl TestBspBuilder {
    fn new() -> Self {
        let mut b = Self {
            shaders: Vec::new(),
            planes: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            faces: Vec::new(),
            world_brushes: Vec::new(),
            world_faces: Vec::new(),
            inline_models: Vec::new(),
        };
        // Plane 0: root BSP splitting plane at x = 0.
        b.add_plane(Vec3::X, 0.0);
        b
    }

    fn add_shader(&mut self, name: &str, surface_flags: u32, content_flags: u32) -> i32 {
        let idx = self.shaders.len() as i32;
        self.shaders.push(BspShader {
            name: name.to_owned(),
            surface_flags: surface_flags as i32,
            content_flags: content_flags as i32,
        });
        idx
    }

    fn add_plane(&mut self, normal: Vec3, dist: f32) -> i32 {
        let idx = self.planes.len() as i32;
        self.planes.push(BspPlane { normal, dist });
        idx
    }

    /// Add an axial box brush `[mins, maxs]` to the worldspawn model.
    fn add_world_box(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> i32 {
        let brush_idx = self.push_box_brush(mins, maxs, shader_num);
        self.world_brushes.push(brush_idx);
        brush_idx
    }

    /// Add a custom convex brush defined by outward `(normal, dist)` planes to worldspawn.
    fn add_world_convex_brush(&mut self, planes: &[(Vec3, f32)], shader_num: i32) -> i32 {
        let first_side = self.brush_sides.len() as i32;
        for &(normal, dist) in planes {
            let plane_num = self.add_plane(normal.normalize(), dist);
            self.brush_sides.push(BspBrushSide {
                plane_num,
                shader_num,
            });
        }
        let brush_idx = self.brushes.len() as i32;
        self.brushes.push(BspBrush {
            first_side,
            num_sides: planes.len() as i32,
            shader_num,
        });
        self.world_brushes.push(brush_idx);
        brush_idx
    }

    /// Add an inline brush model (`*1`, `*2`, ...) containing a single axial box brush.
    fn add_inline_box_model(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> usize {
        let brush_idx = self.push_box_brush(mins, maxs, shader_num);
        let model_idx = 1 + self.inline_models.len();
        self.inline_models.push(BspModel {
            mins,
            maxs,
            first_face: 0,
            num_faces: 0,
            first_brush: brush_idx,
            num_brushes: 1,
        });
        model_idx
    }

    /// Add a `FaceType::Patch` Bezier patch to worldspawn.
    fn add_world_patch(
        &mut self,
        control_points: &[Vec3],
        width: i32,
        height: i32,
        shader_num: i32,
    ) -> i32 {
        let first_vert = self.draw_verts.len() as i32;
        for &pos in control_points {
            self.draw_verts.push(BspDrawVert {
                position: pos,
                uv0: Vec2::ZERO,
                uv1: Vec2::ZERO,
                normal: Vec3::Z,
                color: [255, 255, 255, 255],
            });
        }
        let face_idx = self.faces.len() as i32;
        self.faces.push(BspFace {
            shader_num,
            fog_num: -1,
            face_type: FaceType::Patch,
            first_vert,
            num_verts: control_points.len() as i32,
            first_index: 0,
            num_indexes: 0,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: Vec3::ZERO,
            lightmap_vecs: [Vec3::X, Vec3::Y, Vec3::Z],
            patch_width: width,
            patch_height: height,
        });
        self.world_faces.push(face_idx);
        face_idx
    }

    fn push_box_brush(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> i32 {
        let first_side = self.brush_sides.len() as i32;
        let sides = [
            (Vec3::X, maxs.x),
            (-Vec3::X, -mins.x),
            (Vec3::Y, maxs.y),
            (-Vec3::Y, -mins.y),
            (Vec3::Z, maxs.z),
            (-Vec3::Z, -mins.z),
        ];
        for (normal, dist) in sides {
            let plane_num = self.add_plane(normal, dist);
            self.brush_sides.push(BspBrushSide {
                plane_num,
                shader_num,
            });
        }
        let brush_idx = self.brushes.len() as i32;
        self.brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num,
        });
        brush_idx
    }

    fn build(self) -> ClipMap {
        let num_world_brushes = self.world_brushes.len() as i32;
        let num_world_faces = self.world_faces.len() as i32;

        // 2 leaves on either side of plane 0 (x = 0); both reference all world brushes/patches
        // so arbitrary geometries across x = 0 are tested (and deduplicated by ClipMap).
        let leaves = vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [0, -4096, -4096],
                maxs: [4096, 4096, 4096],
                first_leaf_face: 0,
                num_leaf_faces: num_world_faces,
                first_leaf_brush: 0,
                num_leaf_brushes: num_world_brushes,
            },
            BspLeaf {
                cluster: 1,
                area: 0,
                mins: [-4096, -4096, -4096],
                maxs: [0, 4096, 4096],
                first_leaf_face: 0,
                num_leaf_faces: num_world_faces,
                first_leaf_brush: 0,
                num_leaf_brushes: num_world_brushes,
            },
        ];

        let nodes = vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-4096, -4096, -4096],
            maxs: [4096, 4096, 4096],
        }];

        let mut models = vec![BspModel {
            mins: Vec3::splat(-4096.0),
            maxs: Vec3::splat(4096.0),
            first_face: 0,
            num_faces: num_world_faces,
            first_brush: 0,
            num_brushes: num_world_brushes,
        }];
        models.extend(self.inline_models);

        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: self.shaders,
            planes: self.planes,
            nodes,
            leaves,
            leaf_faces: self.world_faces,
            leaf_brushes: self.world_brushes,
            models,
            brushes: self.brushes,
            brush_sides: self.brush_sides,
            draw_verts: self.draw_verts,
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: self.faces,
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };

        ClipMap::from_bsp(&bsp)
    }
}

fn build_flat_floor_map() -> ClipMap {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/common/stone", SURF_METAL, CONTENTS_SOLID);
    b.add_world_box(
        Vec3::new(-2048.0, -2048.0, -64.0),
        Vec3::new(2048.0, 2048.0, 0.0),
        solid,
    );
    b.build()
}
