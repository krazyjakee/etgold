use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::RenderLayers;
use bevy::image::ImageSampler;
use bevy::light::{DirectionalLightShadowMap, NotShadowCaster};
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_bsp::{BspFace, BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_physics::ClipMap;
use etgold_shader::eval::AUTOSPRITE_QUAD_UVS;
use etgold_shader::{
    DeformVertexes, MapSource, MaterialClass, ShaderDef, ShaderLibrary, ShaderStage, TcGen,
};
use etgold_vfs::{Vfs, VfsConfig};
use image::{ImageFormat, RgbaImage};

use super::deforms::*;
use super::images::*;
use super::inline_models::*;
use super::mesh_builder::*;
use super::pipeline::*;
use super::prepare::*;
use super::pvs::*;
use super::raycast::*;
use super::shader_material::*;
use super::texture_cache::*;
use super::*;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::image_quality::{RenderCvarState, TextureLoadFlags};
use crate::render::lighting::{LightmapTile, MapEntity, SUN_SHADOW_CASTER_LAYER};
use crate::render::material::{
    MultiscaleLuma, Q3EnhancedMaterial, Q3MaterialAnimations, is_fog_only_shader,
};
use crate::render::models::HasModelDeform;
use crate::render::multiview::MULTIVIEW_SCENE_LAYER;
use crate::render::presets::RenderSettings;
use crate::render::shader_remap::ShaderRemapState;
use crate::render::sky::SkyRenderState;
use crate::render::visual_lab::adaptive_patch_subdivisions;
use crate::ui::CvarStore;
use crate::ui::video::VidRestartEvent;
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, LIGHTMAP_BYTES, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH, LUMP_COUNT, LumpKind,
};

mod deformation;
mod geometry;
mod loading;
mod textures;
mod visibility;

/// Minimal valid IBSP v47 with 1 planar face and 1 3x3 patch face using `shader`, one
/// lightmap, 2 PVS clusters and (optionally) a worldspawn model referencing both faces.
fn synthetic_bsp_bytes(shader: &str, with_world_model: bool) -> Vec<u8> {
    let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());

    // Lump 0: Entities
    lumps[LumpKind::Entities.index()] =
        b"{\"classname\" \"worldspawn\"}{\"classname\" \"info_player_deathmatch\" \"origin\" \"0 0 32\" \"angle\" \"90\"}\0"
            .to_vec();

    // Lump 1: Shaders (1 concrete surface)
    let mut shaders = vec![0_u8; 72];
    let name = shader.as_bytes();
    shaders[..name.len()].copy_from_slice(name);
    lumps[LumpKind::Shaders.index()] = shaders;

    // Lump 10: DrawVerts (3 planar + 9 patch = 12 verts)
    let mut verts = Vec::new();
    let push_v = |buf: &mut Vec<u8>, p: [f32; 3], uv: [f32; 2]| {
        for f in p {
            buf.extend_from_slice(&f.to_le_bytes());
        }
        for f in uv {
            buf.extend_from_slice(&f.to_le_bytes());
        }
        for f in uv {
            buf.extend_from_slice(&f.to_le_bytes());
        }
        for f in [0.0_f32, 0.0, 1.0] {
            buf.extend_from_slice(&f.to_le_bytes());
        }
        buf.extend_from_slice(&[255, 255, 255, 255]);
    };
    push_v(&mut verts, [0.0, 0.0, 0.0], [0.0, 0.0]);
    push_v(&mut verts, [64.0, 0.0, 0.0], [1.0, 0.0]);
    push_v(&mut verts, [0.0, 64.0, 0.0], [0.0, 1.0]);
    for r in 0..3 {
        for c in 0..3 {
            push_v(
                &mut verts,
                [
                    c as f32 * 32.0,
                    r as f32 * 32.0,
                    if c == 1 { 8.0 } else { 0.0 },
                ],
                [c as f32 * 0.5, r as f32 * 0.5],
            );
        }
    }
    lumps[LumpKind::DrawVerts.index()] = verts;

    // Lump 11: DrawIndexes (CW in Z-up: 0, 2, 1 so normal-check flips to CCW 0, 1, 2)
    let mut idxs = Vec::new();
    for i in [0_i32, 2, 1] {
        idxs.extend_from_slice(&i.to_le_bytes());
    }
    lumps[LumpKind::DrawIndexes.index()] = idxs;

    // Lump 13: Faces (face 0 planar, face 1 3x3 patch)
    let mut faces = Vec::new();
    let push_face = |buf: &mut Vec<u8>, spec: [i32; 7]| {
        let [ftype, fv, nv, fi, ni, pw, ph] = spec;
        buf.extend_from_slice(&0_i32.to_le_bytes()); // shader 0
        buf.extend_from_slice(&(-1_i32).to_le_bytes()); // fog
        buf.extend_from_slice(&ftype.to_le_bytes());
        buf.extend_from_slice(&fv.to_le_bytes());
        buf.extend_from_slice(&nv.to_le_bytes());
        buf.extend_from_slice(&fi.to_le_bytes());
        buf.extend_from_slice(&ni.to_le_bytes());
        buf.extend_from_slice(&0_i32.to_le_bytes()); // lightmap 0
        buf.extend_from_slice(&0_i32.to_le_bytes());
        buf.extend_from_slice(&0_i32.to_le_bytes());
        buf.extend_from_slice(&(LIGHTMAP_WIDTH as i32).to_le_bytes());
        buf.extend_from_slice(&(LIGHTMAP_HEIGHT as i32).to_le_bytes());
        for _ in 0..12 {
            buf.extend_from_slice(&0.0_f32.to_le_bytes());
        }
        buf.extend_from_slice(&pw.to_le_bytes());
        buf.extend_from_slice(&ph.to_le_bytes());
    };
    push_face(&mut faces, [1, 0, 3, 0, 3, 0, 0]);
    push_face(&mut faces, [2, 3, 9, 0, 0, 3, 3]);
    lumps[LumpKind::Faces.index()] = faces;

    // Lump 14: 1 Lightmap
    lumps[LumpKind::Lightmaps.index()] = vec![200_u8; LIGHTMAP_BYTES];

    // Lump 16: VisData (2 clusters: cluster 0 sees {0}; cluster 1 sees {0, 1})
    let mut vis = Vec::new();
    vis.extend_from_slice(&2_i32.to_le_bytes());
    vis.extend_from_slice(&1_i32.to_le_bytes());
    vis.push(0b0000_0001);
    vis.push(0b0000_0011);
    lumps[LumpKind::VisData.index()] = vis;

    // Lump 7: worldspawn model `*0` covering both faces.
    if with_world_model {
        let mut model = Vec::new();
        for f in [-64.0_f32, -64.0, -64.0, 128.0, 128.0, 64.0] {
            model.extend_from_slice(&f.to_le_bytes());
        }
        for i in [0_i32, 2, 0, 0] {
            model.extend_from_slice(&i.to_le_bytes());
        }
        lumps[LumpKind::Models.index()] = model;
    }

    // Assemble binary IBSP v47
    let mut raw = Vec::new();
    raw.extend_from_slice(&BSP_MAGIC);
    raw.extend_from_slice(&BSP_VERSION.to_le_bytes());
    let dir_start = raw.len();
    raw.resize(dir_start + LUMP_COUNT * 8, 0);
    for kind in LumpKind::ALL {
        let payload = &lumps[kind.index()];
        let off = raw.len() as i32;
        let len = payload.len() as i32;
        let e = dir_start + kind.index() * 8;
        raw[e..e + 4].copy_from_slice(&off.to_le_bytes());
        raw[e + 4..e + 8].copy_from_slice(&len.to_le_bytes());
        raw.extend_from_slice(payload);
    }

    raw
}

fn mesh_face_map(verts: Vec<etgold_bsp::BspDrawVert>, indexes: Vec<i32>) -> (BspMap, BspFace) {
    let mut bsp = two_cluster_map();
    let face = BspFace {
        shader_num: 0,
        fog_num: -1,
        face_type: FaceType::Mesh,
        first_vert: 0,
        num_verts: verts.len() as i32,
        first_index: 0,
        num_indexes: indexes.len() as i32,
        lightmap_num: -1,
        lightmap_x: 0,
        lightmap_y: 0,
        lightmap_width: 0,
        lightmap_height: 0,
        lightmap_origin: glam::Vec3::ZERO,
        lightmap_vecs: [glam::Vec3::ZERO; 3],
        patch_width: 0,
        patch_height: 0,
    };
    bsp.draw_verts = verts;
    bsp.draw_indexes = indexes;
    bsp.faces = vec![face];
    (bsp, face)
}

/// Two-cluster map split at `x = 0`: `+X` = cluster 0 (sees only itself), `-X` = cluster 1
/// (sees both).
fn two_cluster_map() -> BspMap {
    use etgold_bsp::{BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LightGrid, LumpDirEntry};
    let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins,
        maxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: 0,
    };
    BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: Vec::new(),
        planes: vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }],
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-128, -128, -128],
            maxs: [128, 128, 128],
        }],
        leaves: vec![
            leaf(0, [0, -128, -128], [128, 128, 128]),
            leaf(1, [-128, -128, -128], [0, 128, 128]),
        ],
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: Vec::new(),
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: BspVisData {
            num_vecs: 2,
            vec_size: 1,
            vecs: vec![0b01, 0b11],
        },
    }
}

/// Temp VFS whose `etmain/` holds `files` as loose files.
fn temp_vfs(label: &str, files: &[(&str, Vec<u8>)]) -> Arc<Vfs> {
    let root =
        std::env::temp_dir().join(format!("etgold_bsp_loader_{label}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etmain")).expect("etmain dir");
    for (path, bytes) in files {
        let full = root.join("etmain").join(path);
        std::fs::create_dir_all(full.parent().expect("parent dir")).expect("mkdir");
        std::fs::write(&full, bytes).expect("write fixture");
    }
    Arc::new(Vfs::mount(VfsConfig::new(&root, "", "etmain")).expect("mount temp VFS"))
}

fn png_bytes(rgba: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_fn(8, 8, |x, y| {
        let shade = u8::try_from((x * 16 + y * 8).min(255)).unwrap_or(255);
        image::Rgba([rgba[0].saturating_add(shade / 4), rgba[1], rgba[2], rgba[3]])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}
