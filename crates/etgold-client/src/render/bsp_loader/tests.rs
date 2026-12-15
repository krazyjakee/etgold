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

#[test]
fn deformed_surface_autosprite_faces_camera_and_wave_moves_vertices() {
    let quad = [
        glam::Vec3::new(0.0, -16.0, 16.0),
        glam::Vec3::new(0.0, 16.0, 16.0),
        glam::Vec3::new(0.0, 16.0, -16.0),
        glam::Vec3::new(0.0, -16.0, -16.0),
    ];
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::AutoSprite],
        et_positions: quad.to_vec(),
        et_normals: vec![glam::Vec3::X; 4],
        uvs: AUTOSPRITE_QUAD_UVS.to_vec(),
        quads: vec![0],
    };

    // Camera at the origin looking down ET +Y (Bevy -Z), so the sprite must turn to face it.
    let cam = GlobalTransform::from(Transform::IDENTITY);
    let view = EtViewAxes::from_bevy(&cam);
    assert!((view.forward - glam::Vec3::Y).length() < 1e-5);
    let (positions, normals) = surface.evaluate(0.0, Some(view));
    let p: Vec<Vec3> = positions.iter().map(|a| Vec3::from_array(*a)).collect();
    let n = (p[1] - p[0]).cross(p[3] - p[0]).normalize();
    // Bevy camera forward is -Z: the stamp must be perpendicular to it.
    assert!(n.cross(Vec3::NEG_Z).length() < 1e-4, "sprite normal {n:?}");
    let normals = normals.expect("autosprite rewrites normals");
    for normal in normals {
        assert!((Vec3::from_array(normal) - Vec3::Z).length() < 1e-5);
    }
    // Without a camera the geometry is left untouched.
    let (still, none) = surface.evaluate(0.0, None);
    assert!(none.is_none());
    assert_eq!(still[0], et_to_bevy_pos(quad[0]).to_array());

    let waving = Q3DeformedSurface {
        deforms: vec![DeformVertexes::Move {
            offset: glam::Vec3::new(0.0, 0.0, 8.0),
            wave: etgold_shader::WaveForm {
                func: etgold_shader::WaveFunc::Square,
                base: 0.0,
                amplitude: 1.0,
                phase: 0.0,
                freq: 1.0,
            },
        }],
        et_positions: vec![glam::Vec3::ZERO],
        et_normals: vec![glam::Vec3::Z],
        uvs: vec![glam::Vec2::ZERO],
        quads: Vec::new(),
    };
    let (moved, _) = waving.evaluate(0.25, None);
    assert_eq!(moved[0], [0.0, 8.0, 0.0]);
}

#[test]
fn missing_texture_checkerboard_has_expected_size_and_high_contrast() {
    let img = create_missing_texture_image();
    assert_eq!(img.texture_descriptor.size.width, 64);
    assert_eq!(img.texture_descriptor.size.height, 64);
    assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8UnormSrgb);

    let data = img.data.as_ref().expect("checkerboard pixel buffer");
    assert_eq!(data.len(), 64 * 64 * 4);
    // Top-left cell (0,0) = magenta, adjacent cell (8,0) = charcoal.
    assert_eq!(&data[0..4], &[255, 0, 220, 255]);
    let adj = 8 * 4;
    assert_eq!(&data[adj..adj + 4], &[30, 30, 36, 255]);
}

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

#[test]
fn batch_builder_converts_planar_and_patch_faces_with_all_attributes() {
    // Construct minimal valid IBSP v47 with 1 planar face, 1 3x3 patch face, and 2 PVS clusters.
    let raw = synthetic_bsp_bytes("textures/test/brick", false);
    let bsp = BspMap::parse(&raw).expect("synthetic BSP parses");

    let mut builder = MeshBatchBuilder {
        keep_uv1: true,
        want_tangents: true,
        ..MeshBatchBuilder::default()
    };
    builder.append_face(&bsp, 0, &bsp.faces[0]);
    builder.append_face(&bsp, 1, &bsp.faces[1]);
    assert_eq!(builder.solid_faces, 2);
    let patch_tangents: Vec<[f32; 4]> = builder.tangents[3..].to_vec();

    let mesh = builder.build_mesh();
    assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_1).is_some());
    // Unified `VERTEX_COLORS` layout avoids compiling duplicate shader permutations.
    assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
    // 3 planar verts + adaptive patch: curved along U (7 columns), extruded along V
    // (2 rows) = 14 verts (instead of the fixed 7*7 = 49).
    assert_eq!(mesh.count_vertices(), 17);
    assert!(matches!(mesh.indices(), Some(Indices::U16(_))));
    // Mixed planar + patch batch: patch vertices keep their analytic tangents (#213).
    let Some(VertexAttributeValues::Float32x4(tangents)) = mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
    else {
        panic!("tangents");
    };
    assert_eq!(&tangents[3..], patch_tangents.as_slice());
    assert!(tangents[..3].iter().all(|t| t[3] != 0.0));

    // Classic (no normal maps) batches skip TANGENT / MikkTSpace; unlit batches drop UV_1.
    let mut lean = MeshBatchBuilder::default();
    lean.append_face(&bsp, 0, &bsp.faces[0]);
    let lean = lean.build_mesh();
    assert!(lean.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
    assert!(lean.attribute(Mesh::ATTRIBUTE_UV_1).is_none());
    assert!(lean.attribute(Mesh::ATTRIBUTE_COLOR).is_some());

    // Verify PvsCluster visibility queries.
    let c0 = PvsCluster::single(0);
    let c1 = PvsCluster::single(1);
    assert!(c0.is_visible_from(&bsp, 0));
    assert!(!c1.is_visible_from(&bsp, 0));
    assert!(c0.is_visible_from(&bsp, 1));
    assert!(c1.is_visible_from(&bsp, 1));
}

#[test]
fn foliage_expands_one_model_copy_per_patch_width_instance() {
    use etgold_bsp::BspDrawVert;
    let vert = |p: [f32; 3], color: [u8; 4]| BspDrawVert {
        position: glam::Vec3::from_array(p),
        uv0: glam::Vec2::ZERO,
        uv1: glam::Vec2::ZERO,
        normal: glam::Vec3::Z,
        color,
    };
    // Model: one triangle (3 verts, patchHeight = 3); instances follow (patchWidth).
    let model = [
        vert([0.0, 0.0, 0.0], [255; 4]),
        vert([8.0, 0.0, 0.0], [255; 4]),
        vert([0.0, 0.0, 16.0], [255; 4]),
    ];
    let make_face = |instances: usize| {
        let mut verts = model.to_vec();
        for i in 0..instances {
            verts.push(vert(
                [100.0 * i as f32, 50.0, 10.0],
                [10 * i as u8, 0, 0, 255],
            ));
        }
        verts
    };

    let mut builder = MeshBatchBuilder {
        foliage_height_scale: Some(2.0),
        ..MeshBatchBuilder::default()
    };
    let widths = [4_usize, 7, 1];
    for &w in &widths {
        builder.append_foliage(&make_face(w), &[0, 1, 2], 3, w);
    }
    // Acceptance (#66): rendered instances == sum of the BSP patchWidth values.
    let expected: usize = widths.iter().sum();
    assert_eq!(builder.foliage_instances, expected);
    assert_eq!(builder.positions.len(), expected * 3);
    assert_eq!(builder.indices.len(), expected * 3);

    // Instance 1 of the first face: translated by its origin, height scaled by r_drawfoliage.
    let top = Vec3::from_array(builder.positions[3 + 2]);
    let expected_top = et_to_bevy_pos(glam::Vec3::new(100.0, 50.0, 10.0 + 32.0));
    assert!((top - expected_top).length() < 1e-4, "{top:?}");
    // Radix thinning factor rides in UV_1.x.
    assert_eq!(builder.uv1s[3][0], foliage_radix(1));
    assert_eq!(foliage_radix(0), 1.0);
    assert_eq!(foliage_radix(3), 1.5625);

    // Malformed surfaces (too few verts) are ignored without panicking.
    builder.append_foliage(&model[..2], &[0, 1, 2], 3, 5);
    assert_eq!(builder.foliage_instances, expected);
}

#[test]
fn vid_restart_reloads_latched_cvars_and_requests_active_map_reload() {
    #[derive(Resource, Default)]
    struct CapturedLoads(Vec<String>);

    fn collect_loads(mut reader: MessageReader<LoadMapRequest>, mut out: ResMut<CapturedLoads>) {
        for req in reader.read() {
            out.0.push(req.map_name.clone());
        }
    }

    let mut app = App::new();
    let mut store = CvarStore::default();
    crate::render::image_quality::register_render_cvars(&mut store.0);
    crate::ui::video::register_video_cvars(&mut store.0);
    store.0.set("r_picmip", "2").unwrap();
    store.0.set("r_mapOverBrightBits", "3").unwrap();
    store.0.set("r_overBrightBits", "1").unwrap();
    store.0.set("r_textureAnisotropy", "16").unwrap();

    app.insert_resource(store)
        .init_resource::<RenderCvarState>()
        .init_resource::<RenderSettings>()
        .init_resource::<TextureCache>()
        .init_resource::<Assets<Image>>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<CapturedLoads>()
        .add_message::<VidRestartEvent>()
        .add_message::<LoadMapRequest>()
        .add_systems(Update, (handle_vid_restart_system, collect_loads).chain());

    // Without a loaded map, vid_restart still applies latched cvars and emits no map reload.
    // `vid_restart` applies the latched values before the renderer restarts.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .apply_latched();
    app.world_mut().write_message(VidRestartEvent);
    app.update();

    assert_eq!(app.world().resource::<RenderCvarState>().texture.picmip, 2);
    assert_eq!(
        app.world().resource::<RenderCvarState>().texture.anisotropy,
        16
    );
    assert_eq!(app.world().resource::<TextureCache>().quality().picmip, 2);
    assert_eq!(
        app.world().resource::<TextureCache>().quality().anisotropy,
        16
    );
    // 3 - 1 = 2 bits -> DEFAULT_LIGHTMAP_OVERBRIGHT (4.0).
    assert!(
        (app.world().resource::<RenderSettings>().lightmap_overbright
            - super::super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT)
            .abs()
            < 1e-4
    );
    assert!(app.world().resource::<CapturedLoads>().0.is_empty());

    // With an active map loaded, vid_restart updates overbright and triggers LoadMapRequest.
    app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("goldrush".to_owned());
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_overBrightBits", "0")
        .unwrap();
    // `vid_restart` applies the latched values before the renderer restarts.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .apply_latched();
    app.world_mut().write_message(VidRestartEvent);
    app.update();

    // 3 - 0 = 3 bits -> 2 * DEFAULT_LIGHTMAP_OVERBRIGHT (8.0).
    assert!(
        (app.world().resource::<RenderSettings>().lightmap_overbright
            - 2.0 * super::super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT)
            .abs()
            < 1e-4
    );
    assert_eq!(
        app.world().resource::<CapturedLoads>().0,
        vec!["goldrush".to_owned()]
    );
}

#[test]
fn resolve_pvs_cluster_freezes_cluster_while_r_lockpvs_is_enabled() {
    use etgold_bsp::{BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LightGrid, LumpDirEntry};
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
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [0, -128, -128],
                maxs: [128, 128, 128],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 0,
            },
            BspLeaf {
                cluster: 1,
                area: 0,
                mins: [-128, -128, -128],
                maxs: [0, 128, 128],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 0,
            },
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
        vis_data: BspVisData::default(),
    };

    let mut locked = None;
    // Unlocked: +X is cluster 0, -X is cluster 1.
    assert_eq!(
        resolve_pvs_cluster(&bsp, glam::Vec3::new(32.0, 0.0, 0.0), false, &mut locked),
        0
    );
    assert_eq!(locked, None);
    // Lock at cluster 0, then move camera into cluster 1 -> stays frozen at cluster 0.
    assert_eq!(
        resolve_pvs_cluster(&bsp, glam::Vec3::new(32.0, 0.0, 0.0), true, &mut locked),
        0
    );
    assert_eq!(
        resolve_pvs_cluster(&bsp, glam::Vec3::new(-32.0, 0.0, 0.0), true, &mut locked),
        0
    );
    assert_eq!(locked, Some(0));
    // Unlock -> immediately resolves cluster 1 again.
    assert_eq!(
        resolve_pvs_cluster(&bsp, glam::Vec3::new(-32.0, 0.0, 0.0), false, &mut locked),
        1
    );
    assert_eq!(locked, None);
}

#[test]
fn ray_aabb_pre_reject_matches_slab_geometry() {
    let (lo, hi) = (glam::Vec3::splat(-1.0), glam::Vec3::splat(1.0));
    let o = glam::Vec3::new(-10.0, 0.0, 0.0);
    assert!(ray_hits_aabb(o, glam::Vec3::X, lo, hi, 100.0));
    // Too short, behind, or parallel outside the slab.
    assert!(!ray_hits_aabb(o, glam::Vec3::X, lo, hi, 5.0));
    assert!(!ray_hits_aabb(o, glam::Vec3::NEG_X, lo, hi, 100.0));
    assert!(!ray_hits_aabb(
        glam::Vec3::new(-10.0, 5.0, 0.0),
        glam::Vec3::X,
        lo,
        hi,
        100.0
    ));
    // Origin inside the box always passes.
    assert!(ray_hits_aabb(glam::Vec3::ZERO, glam::Vec3::Y, lo, hi, 0.5));
}

#[test]
fn raycast_bsp_shader_returns_hit_face_shader_name_and_distance() {
    use etgold_bsp::{
        BspDrawVert, BspHeader, BspModel, BspShader, BspVisData, LightGrid, LumpDirEntry,
    };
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
        shaders: vec![BspShader {
            name: "textures/oasis/sand_wall".to_owned(),
            surface_flags: 0,
            content_flags: 1,
        }],
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: vec![BspModel {
            mins: glam::Vec3::splat(-128.0),
            maxs: glam::Vec3::splat(128.0),
            first_face: 0,
            num_faces: 1,
            first_brush: 0,
            num_brushes: 0,
        }],
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: vec![
            BspDrawVert {
                position: glam::Vec3::new(100.0, -32.0, -32.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_X,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(100.0, 32.0, -32.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_X,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(100.0, 0.0, 64.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_X,
                color: [255; 4],
            },
        ],
        draw_indexes: vec![0, 1, 2],
        fogs: Vec::new(),
        faces: vec![BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert: 0,
            num_verts: 3,
            first_index: 0,
            num_indexes: 3,
            lightmap_num: 2,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 128,
            lightmap_height: 128,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::ZERO, glam::Vec3::ZERO, glam::Vec3::NEG_X],
            patch_width: 0,
            patch_height: 0,
        }],
        lightmaps: Vec::new(),
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: BspVisData::default(),
    };

    let hit = raycast_bsp_shader(&bsp, None, glam::Vec3::ZERO, glam::Vec3::X, 1024.0);
    assert_eq!(hit.shader_name.as_deref(), Some("textures/oasis/sand_wall"));
    assert!((hit.distance - 100.0).abs() < 1e-3);
    assert_eq!(hit.face_type, Some("Planar"));
    assert_eq!(hit.lightmap_num, Some(2));

    let miss = raycast_bsp_shader(&bsp, None, glam::Vec3::ZERO, glam::Vec3::NEG_X, 1024.0);
    assert!(miss.shader_name.is_none());
}

#[test]
fn compact_indices_switches_to_u32_only_past_u16_range() {
    use crate::render::models::build_compact_indices;

    assert!(matches!(
        build_compact_indices(vec![0, 1, 65_535], 65_536),
        Indices::U16(v) if v == vec![0, 1, 65_535]
    ));
    assert!(matches!(
        build_compact_indices(vec![0, 1, 65_536], 65_537),
        Indices::U32(_)
    ));
}

#[test]
fn atlas_tile_remaps_lightmap_uvs_and_tcgen_lightmap_shaders_opt_out() {
    let tile = LightmapTile {
        page: 0,
        uv_rect: Rect::new(0.5, 0.25, 0.625, 0.5),
        inset: Vec2::ZERO,
    };
    let builder = MeshBatchBuilder {
        uv1_tile: Some(tile),
        ..MeshBatchBuilder::default()
    };
    assert_eq!(
        builder.lightmap_uv(glam::Vec2::new(0.5, 1.0)),
        [0.5625, 0.5]
    );
    let lib = ShaderLibrary::default();
    let plain = lib.get_or_default("textures/test/brick");
    assert!(!shader_has_lightmap_tcgen_texture(&plain));
    let mut detail = plain.clone();
    detail.stages.push(ShaderStage {
        map: Some(MapSource::Map("textures/test/detail".to_owned())),
        tc_gen: TcGen::Lightmap,
        ..ShaderStage::default()
    });
    assert!(shader_has_lightmap_tcgen_texture(&detail));
    assert!(shader_reads_lightmap_uv(&detail));
}

#[test]
fn deformed_batches_get_padded_bounds_instead_of_no_frustum_culling() {
    let wave = etgold_shader::WaveForm {
        func: etgold_shader::WaveFunc::Sin,
        base: 2.0,
        amplitude: 6.0,
        phase: 0.0,
        freq: 1.0,
    };
    let deforms = vec![DeformVertexes::Wave { div: 64.0, wave }];
    let mut builder = MeshBatchBuilder {
        deform: Some(DeformCapture::default()),
        ..MeshBatchBuilder::default()
    };
    for p in [[0.0, 0.0, 0.0], [32.0, 0.0, 0.0], [0.0, 0.0, 32.0]] {
        let et = glam::Vec3::from_array(p);
        builder.positions.push(et_to_bevy_pos(et).to_array());
        builder.capture_deform_vertex(et, glam::Vec3::Z, glam::Vec2::ZERO);
    }
    let aabb = builder
        .deform_aabb(&deforms)
        .expect("deformed batch has bounds");
    let surface =
        Q3DeformedSurface::from_capture(deforms.clone(), builder.deform.clone().expect("capture"));
    // Every evaluated position over a full period stays inside the padded bounds.
    for step in 0..64 {
        let (positions, _) = surface.evaluate(step as f32 / 64.0, None);
        let (min, max) = (Vec3::from(aabb.min()), Vec3::from(aabb.max()));
        for p in positions {
            let p = Vec3::from_array(p);
            assert!(
                p.cmpge(min).all() && p.cmple(max).all(),
                "{p:?} outside {aabb:?}"
            );
        }
    }
    // Static batches carry no deform bounds (Bevy computes their Aabb).
    assert!(MeshBatchBuilder::default().deform_aabb(&deforms).is_none());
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

fn quad_verts(origins: &[glam::Vec3]) -> Vec<etgold_bsp::BspDrawVert> {
    origins
        .iter()
        .flat_map(|o| {
            [
                [-8.0, 0.0, -8.0],
                [8.0, 0.0, -8.0],
                [8.0, 0.0, 8.0],
                [-8.0, 0.0, 8.0],
            ]
            .map(|c| etgold_bsp::BspDrawVert {
                position: *o + glam::Vec3::from_array(c),
                uv0: glam::Vec2::new(0.3, 0.7),
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_Y,
                color: [255; 4],
            })
        })
        .collect()
}

#[test]
fn multi_quad_autosprite_mesh_faces_capture_every_quad() {
    let origins = [
        glam::Vec3::new(0.0, 0.0, 0.0),
        glam::Vec3::new(64.0, 0.0, 0.0),
        glam::Vec3::new(0.0, 64.0, 32.0),
    ];
    let indexes: Vec<i32> = (0..3)
        .flat_map(|q| [0, 1, 2, 0, 2, 3].map(|i| q * 4 + i))
        .collect();
    let (bsp, face) = mesh_face_map(quad_verts(&origins), indexes.clone());
    let mut sprite = MeshBatchBuilder::for_shader(
        &ShaderDef {
            deform_vertexes: vec![DeformVertexes::AutoSprite],
            ..ShaderLibrary::default_for_texture("textures/test/flare")
        },
        false,
        1.0,
    );
    sprite.append_face(&bsp, 0, &face);
    let capture = sprite.deform.clone().expect("autosprite capture");
    assert_eq!(capture.quads, vec![0, 4, 8]);
    // Every quad is rebuilt as an `RB_AddQuadStamp` stamp with square UVs.
    assert_eq!(sprite.indices.len(), 18);
    assert_eq!(sprite.uv0s[4], AUTOSPRITE_QUAD_UVS[0].to_array());
    assert_eq!(sprite.uv0s[11], AUTOSPRITE_QUAD_UVS[3].to_array());

    // Each quad faces the camera around its own centroid.
    let surface = Q3DeformedSurface::from_capture(vec![DeformVertexes::AutoSprite], capture);
    let view = EtViewAxes {
        forward: glam::Vec3::X,
        left: glam::Vec3::Y,
        up: glam::Vec3::Z,
    };
    let (positions, normals) = surface.evaluate(0.0, Some(view));
    for (q, origin) in origins.iter().enumerate() {
        let quad: Vec<glam::Vec3> = positions[q * 4..q * 4 + 4]
            .iter()
            .map(|p| bevy_to_et_pos(Vec3::from_array(*p)))
            .collect();
        let mid = quad.iter().copied().sum::<glam::Vec3>() * 0.25;
        assert!((mid - *origin).length() < 1e-3, "quad {q} centroid {mid}");
        for corner in &quad {
            assert!(
                (corner.x - origin.x).abs() < 1e-3,
                "quad {q} not camera facing"
            );
        }
    }
    assert_eq!(normals.expect("sprite normals").len(), 12);

    // autosprite2 keeps the face triangles but still captures all quads.
    let mut sprite2 = MeshBatchBuilder::for_shader(
        &ShaderDef {
            deform_vertexes: vec![DeformVertexes::AutoSprite2],
            ..ShaderLibrary::default_for_texture("textures/test/beam")
        },
        false,
        1.0,
    );
    sprite2.append_face(&bsp, 0, &face);
    assert_eq!(sprite2.deform.expect("capture").quads, vec![0, 4, 8]);
    assert_eq!(sprite2.indices.len(), indexes.len());
}

#[test]
fn deform_text_faces_are_not_drawn() {
    let (bsp, face) = mesh_face_map(quad_verts(&[glam::Vec3::ZERO]), vec![0, 1, 2, 0, 2, 3]);
    let mut builder = MeshBatchBuilder::for_shader(
        &ShaderDef {
            deform_vertexes: vec![DeformVertexes::Text(0)],
            ..ShaderLibrary::default_for_texture("textures/test/scoreboard")
        },
        false,
        1.0,
    );
    builder.append_face(&bsp, 0, &face);
    assert!(builder.is_empty());
}

#[test]
fn normal_deform_surfaces_rewrite_normals_every_frame() {
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::Normal {
            amplitude: 0.4,
            frequency: 3.0,
        }],
        et_positions: vec![glam::Vec3::new(12.5, 3.25, 40.0); 2],
        et_normals: vec![glam::Vec3::Z; 2],
        uvs: vec![glam::Vec2::ZERO; 2],
        quads: Vec::new(),
    };
    let mut builder = MeshBatchBuilder::for_shader(
        &ShaderDef {
            deform_vertexes: surface.deforms.clone(),
            ..ShaderLibrary::default_for_texture("textures/test/rippled")
        },
        false,
        1.0,
    );
    assert!(builder.deform.is_some(), "normal deforms are captured");
    builder.positions.clear();
    let (positions, normals) = surface.evaluate(0.5, None);
    assert_eq!(
        positions[0],
        et_to_bevy_pos(surface.et_positions[0]).to_array()
    );
    let normals = normals.expect("normal deform writes normals");
    let n = Vec3::from_array(normals[0]);
    assert!((n.length() - 1.0).abs() < 1e-4);
    assert!(n.dot(Vec3::Y) < 0.9999, "normal perturbed: {n}");
}

#[test]
fn model_deforms_wave_shared_meshes_and_follow_external_reposing() {
    let wave = etgold_shader::WaveForm {
        func: etgold_shader::WaveFunc::Sin,
        base: 0.0,
        amplitude: 0.0,
        phase: 0.0,
        freq: 0.0,
    };
    // Static `wave` deforms do not animate the mesh: nothing to register.
    assert!(
        Q3DeformedSurface::for_model(&[DeformVertexes::AutoSprite], &[glam::Vec3::ZERO], &[], &[])
            .is_none()
    );
    let deforms = [DeformVertexes::Move {
        offset: glam::Vec3::new(0.0, 0.0, 4.0),
        wave: etgold_shader::WaveForm { base: 1.0, ..wave },
    }];
    let rest = [glam::Vec3::new(1.0, 2.0, 3.0)];
    let surface =
        Q3DeformedSurface::for_model(&deforms, &rest, &[glam::Vec3::Z], &[glam::Vec2::ZERO])
            .expect("move deform animates");

    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<crate::render::material::Q3MaterialAnimations>()
        .add_systems(Update, update_q3_deforms_system);
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![et_to_bevy_pos(rest[0]).to_array()],
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]]);
    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    app.world_mut()
        .resource_mut::<crate::render::material::Q3MaterialAnimations>()
        .register_model_deform(&handle, surface);
    let mesh_entity = app.world_mut().spawn(Mesh3d(handle.clone())).id();
    let position = |app: &App| -> glam::Vec3 {
        match app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&handle)
            .and_then(|m| m.attribute(Mesh::ATTRIBUTE_POSITION))
        {
            Some(VertexAttributeValues::Float32x3(p)) => bevy_to_et_pos(Vec3::from_array(p[0])),
            _ => panic!("positions"),
        }
    };
    // No entity carries `Q3DeformedSurface`: the registry drives the model mesh and tags
    // `HasModelDeform` on the spawned `Mesh3d` entity automatically.
    app.update();
    assert!(app.world().get::<HasModelDeform>(mesh_entity).is_some());
    assert!((position(&app) - glam::Vec3::new(1.0, 2.0, 7.0)).length() < 1e-4);
    app.update();
    assert!((position(&app) - glam::Vec3::new(1.0, 2.0, 7.0)).length() < 1e-4);

    // Another system re-poses the mesh (vertex animation): the deform composes with it.
    if let Some(mut mesh) = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .get_mut(&handle)
    {
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![et_to_bevy_pos(glam::Vec3::new(-5.0, 0.0, 0.0)).to_array()],
        );
    }
    app.update();
    assert!((position(&app) - glam::Vec3::new(-5.0, 0.0, 4.0)).length() < 1e-4);

    // Dropping the mesh prunes the registry entry.
    app.world_mut()
        .resource_mut::<Assets<Mesh>>()
        .remove(&handle);
    app.update();
    assert!(
        app.world()
            .resource::<crate::render::material::Q3MaterialAnimations>()
            .model_deforms
            .is_empty()
    );
}

#[test]
fn deform_system_skips_mesh_upload_for_culled_batches() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<Assets<Mesh>>()
        .add_systems(Update, update_q3_deforms_system);
    let rest = [0.0_f32, 0.0, 0.0];
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![rest]);
    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::Move {
            offset: glam::Vec3::new(0.0, 0.0, 8.0),
            wave: etgold_shader::WaveForm {
                func: etgold_shader::WaveFunc::Sin,
                base: 1.0,
                amplitude: 0.0,
                phase: 0.0,
                freq: 1.0,
            },
        }],
        et_positions: vec![glam::Vec3::ZERO],
        et_normals: vec![glam::Vec3::Z],
        uvs: vec![glam::Vec2::ZERO],
        quads: Vec::new(),
    };
    let entity = app
        .world_mut()
        .spawn((surface, Mesh3d(handle.clone()), ViewVisibility::HIDDEN))
        .id();
    let position = |app: &App| -> [f32; 3] {
        let meshes = app.world().resource::<Assets<Mesh>>();
        match meshes
            .get(&handle)
            .and_then(|m| m.attribute(Mesh::ATTRIBUTE_POSITION))
        {
            Some(VertexAttributeValues::Float32x3(p)) => p[0],
            _ => panic!("positions"),
        }
    };
    let ticks_before = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;
    app.update();
    // Off-screen (culled) deformed batch: no CPU deform and no `Assets<Mesh>` mutation.
    assert_eq!(position(&app), rest);
    let ticks_after = app
        .world()
        .get_resource_change_ticks::<Assets<Mesh>>()
        .expect("ticks")
        .changed;
    assert_eq!(ticks_before, ticks_after);

    app.world_mut()
        .entity_mut(entity)
        .insert(ViewVisibility::VISIBLE);
    app.update();
    assert_eq!(position(&app), [0.0, 8.0, 0.0]);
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

#[test]
fn pvs_system_culls_per_view_without_minus_one_poisoning() {
    let mut app = App::new();
    app.init_resource::<LoadedMapAssets>()
        .init_resource::<RenderSettings>()
        .init_resource::<SkyRenderState>()
        .add_systems(Update, pvs_visibility_system);
    {
        let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
        loaded.bsp = Some(Arc::new(two_cluster_map()));
        // Sky only in cluster 1, which cluster 0 cannot see.
        loaded.sky_clusters = vec![1];
    }
    // Main camera inside cluster 0 (ET +X).
    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(32.0, 0.0, 0.0))),
    ));
    let spawn = |app: &mut App, clusters: Vec<i32>, layers_only: bool| -> Entity {
        let mut e = app.world_mut().spawn((
            PvsCluster::from_clusters(clusters),
            Visibility::Inherited,
            all_scene_layers(),
        ));
        if layers_only {
            e.insert(PvsCullByLayers);
        }
        e.id()
    };
    let far = spawn(&mut app, vec![1], false);
    let near = spawn(&mut app, vec![0], false);
    // Unclustered batch (kept apart from clustered ones): visible from everywhere.
    let unclustered = spawn(&mut app, Vec::new(), false);
    let far_light = spawn(&mut app, vec![1], true);
    // Merged sun shadow casters (#213) are never camera-PVS-culled so exterior bunker roofs
    // and walls outside the viewer's PVS still block directional sunlight.
    let sun_caster = |app: &mut App, clusters: Vec<i32>| -> Entity {
        app.world_mut()
            .spawn((
                PvsCluster::from_clusters(clusters),
                Visibility::Inherited,
                sun_shadow_caster_layers(true),
                SunShadowCasterBatch,
            ))
            .id()
    };
    let near_caster = sun_caster(&mut app, vec![0]);
    let far_caster = sun_caster(&mut app, vec![1]);
    app.update();

    let vis = |app: &App, e: Entity| *app.world().get::<Visibility>(e).expect("vis");
    let layers = |app: &App, e: Entity| app.world().get::<RenderLayers>(e).expect("l").clone();
    assert_eq!(vis(&app, far), Visibility::Hidden);
    assert_eq!(vis(&app, near), Visibility::Inherited);
    assert_eq!(vis(&app, unclustered), Visibility::Inherited);
    assert_eq!(layers(&app, near), RenderLayers::layer(0));
    // Layer-culled entities keep their externally owned `Visibility`.
    assert_eq!(vis(&app, far_light), Visibility::Inherited);
    assert_eq!(layers(&app, far_light), RenderLayers::none());
    assert!(app.world().resource::<SkyRenderState>().sky_pvs_culled);
    assert_eq!(
        layers(&app, near_caster),
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    );
    assert_eq!(
        layers(&app, far_caster),
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    );
    assert_eq!(vis(&app, far_caster), Visibility::Inherited);

    // A multiview PIP camera in cluster 1 sees `far` through its own layer only; the main
    // view keeps culling it.
    app.world_mut().spawn((
        crate::render::multiview::MultiviewCamera { pid: 3 },
        GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(-32.0, 0.0, 0.0))),
    ));
    app.update();
    assert_eq!(vis(&app, far), Visibility::Inherited);
    assert_eq!(
        layers(&app, far),
        RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
    );
    assert_eq!(
        layers(&app, near),
        RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER])
    );
    assert_eq!(
        layers(&app, far_light),
        RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
    );
    // Sun casters remain active on the caster layer regardless of camera PVS.
    assert_eq!(
        layers(&app, far_caster),
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    );
    assert_eq!(vis(&app, far_caster), Visibility::Inherited);
    assert_eq!(
        layers(&app, near_caster),
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    );

    // In-place cluster edits (pooled decals) are re-checked without a view change.
    app.world_mut()
        .get_mut::<PvsCluster>(near)
        .expect("pvs")
        .clusters = vec![1];
    app.update();
    assert_eq!(
        layers(&app, near),
        RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
    );

    // Shadow-casting entities carrying `SUN_SHADOW_CASTER_LAYER` (e.g. budgeted map
    // PointLights) keep layer 27 while any scene view sees them (#369).
    let shadowed_light = app
        .world_mut()
        .spawn((
            PvsCluster::single(0),
            Visibility::Inherited,
            RenderLayers::from_layers(&[0, SUN_SHADOW_CASTER_LAYER]),
            PvsCullByLayers,
        ))
        .id();
    app.update();
    assert_eq!(
        layers(&app, shadowed_light),
        RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER, SUN_SHADOW_CASTER_LAYER])
    );
}

#[test]
fn static_brush_classes_and_placed_bounds() {
    assert!(is_static_brush_class("func_explosive"));
    assert!(is_static_brush_class("FUNC_STATIC"));
    assert!(!is_static_brush_class("script_mover"));
    assert!(!is_static_brush_class("func_door"));
    let origin = et_to_bevy_pos(glam::Vec3::new(100.0, 0.0, 0.0));
    let transform = Transform::from_translation(origin);
    let half = glam::Vec3::splat(8.0);
    let (lo, hi) = placed_bounds_et(-half, half, &transform);
    assert!(
        (lo - glam::Vec3::new(91.0, -9.0, -9.0)).length() < 1e-3,
        "{lo:?}"
    );
    assert!(
        (hi - glam::Vec3::new(109.0, 9.0, 9.0)).length() < 1e-3,
        "{hi:?}"
    );
}

#[test]
fn inline_submodel_local_view_axes_unrotate_camera_by_entity_rotation() {
    let cam = GlobalTransform::from(Transform::IDENTITY);
    let entity = GlobalTransform::from(Transform::from_rotation(Quat::from_rotation_y(
        std::f32::consts::FRAC_PI_2,
    )));
    let local = EtViewAxes::from_bevy_local(&cam, &entity);
    // Camera looks Bevy -Z; entity is rotated +90 deg around Y, so inv(-90 deg) maps -Z -> +X (ET +X).
    assert!((local.forward - glam::Vec3::X).length() < 1e-4);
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

#[test]
fn texture_cache_evicts_unreferenced_textures_of_previous_maps() {
    let vfs = temp_vfs(
        "evict",
        &[
            ("textures/test/a.png", png_bytes([200, 10, 10, 255])),
            ("textures/test/b.png", png_bytes([10, 200, 10, 255])),
            ("textures/test/c.png", png_bytes([10, 10, 200, 255])),
        ],
    );
    let flags = TextureLoadFlags::default();
    let mut images = Assets::<Image>::default();
    let mut cache = TextureCache::default();

    // Map 1 uses a, b and c; c stays referenced elsewhere (e.g. a live model material).
    cache.begin_map_generation();
    let (a, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/a", false);
    let (b, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/b", false);
    let (c, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/c", false);

    // Canonical, label-free samplers (#204) and GPU-only pixels.
    let (ia, ib) = (images.get(&a).expect("a"), images.get(&b).expect("b"));
    assert_eq!(
        ia.sampler, ib.sampler,
        "identical textures share one sampler"
    );
    assert!(matches!(&ia.sampler, ImageSampler::Descriptor(d) if d.label.is_none()));
    assert_eq!(ia.asset_usage, RenderAssetUsages::RENDER_WORLD);
    drop((a, b));

    // Map 2 only uses b: a hit, never a second decode.
    cache.begin_map_generation();
    let image_count = images.len();
    let (b2, fresh) = cache.load_diffuse(&vfs, &mut images, "textures/test/b", false);
    assert!(fresh.is_none(), "cache hit");
    assert_eq!(images.len(), image_count, "no duplicate image on a hit");
    assert_eq!(cache.len(), 3);
    assert_eq!(
        cache.evict_unreferenced(),
        1,
        "only map 1's unreferenced texture goes"
    );
    assert!(
        cache
            .cached_diffuse_dims("textures/test/a", false, flags)
            .is_none()
    );
    assert!(
        cache
            .cached_diffuse_dims("textures/test/b", false, flags)
            .is_some()
    );
    assert!(
        cache
            .cached_diffuse_dims("textures/test/c", false, flags)
            .is_some(),
        "textures still referenced elsewhere are kept"
    );

    // Unload: nothing referenced, nothing used by the new generation.
    drop((b2, c));
    cache.begin_map_generation();
    cache.schedule_eviction();
    let mut evicted = None;
    for _ in 0..=TEXTURE_EVICTION_DELAY_FRAMES {
        evicted = evicted.or(cache.tick_eviction());
    }
    assert_eq!(evicted, Some(2));
    assert!(cache.is_empty());
    assert!(!cache.eviction_pending());
}

#[test]
fn missing_textures_and_pbr_overrides_are_negatively_cached() {
    let vfs = temp_vfs(
        "negative",
        &[("textures/test/a.png", png_bytes([90, 90, 90, 255]))],
    );
    let mut images = Assets::<Image>::default();
    let mut cache = TextureCache::default();
    let (missing, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/none", false);
    assert_eq!(Some(&missing), cache.missing_fallback.as_ref());
    assert!(cache.missing_paths.contains("textures/test/none"));
    let (_, rgba) = cache.load_diffuse(&vfs, &mut images, "textures/test/a", false);
    let pyramid = rgba.as_deref().map(MultiscaleLuma::from_diffuse);
    let normal = cache.load_or_generate_normal(
        &vfs,
        &mut images,
        "textures/test/a",
        pyramid.as_ref(),
        MaterialClass::Generic,
        false,
    );
    assert!(normal.is_some(), "procedural normal generated");
    assert!(cache.missing_paths.contains("textures/test/a_n"));
    // Matte dielectric surfaces skip procedural ORM synthesis (using scalar roughness).
    let generic = MaterialClass::Generic;
    assert!(!cache.pbr_maps_missing("textures/test/a", 0.7, 0.0, generic, false));
    // Glossy / metallic surfaces still synthesize a procedural ORM map when missing.
    assert!(cache.pbr_maps_missing("textures/test/a", 0.35, 0.85, generic, false));
    let pyramid = cache.decode_pbr_pyramid(&vfs, "textures/test/a");
    let rough = cache.load_or_generate_roughness(
        &vfs,
        &mut images,
        "textures/test/a",
        pyramid.as_ref(),
        0.35,
        0.85,
        generic,
    );
    assert!(rough.is_some());
    assert!(!cache.pbr_maps_missing("textures/test/a", 0.35, 0.85, generic, false));
    assert!(cache.missing_paths.contains("textures/test/a_r"));
}

#[test]
fn diffuse_alpha_detection_and_fog_only_shadow_skip_work() {
    let vfs = temp_vfs(
        "alpha_and_fog",
        &[
            ("textures/test/opaque.png", png_bytes([120, 120, 120, 255])),
            ("textures/test/cutout.png", png_bytes([120, 120, 120, 128])),
        ],
    );
    let mut images = Assets::<Image>::default();
    let mut cache = TextureCache::default();
    let (_, opaque_alpha) =
        cache.load_diffuse_with_alpha(&vfs, &mut images, "textures/test/opaque", false);
    let (_, cutout_alpha) =
        cache.load_diffuse_with_alpha(&vfs, &mut images, "textures/test/cutout", false);
    let (_, missing_alpha) =
        cache.load_diffuse_with_alpha(&vfs, &mut images, "textures/test/absent", false);
    assert!(!opaque_alpha);
    assert!(cutout_alpha);
    assert!(!missing_alpha);

    // Multiscale normals with `want_height = false` must not populate `heights` (#362).
    cache.configure_visual_lab(true, None);
    let src = cache.decode_pbr_pyramid(&vfs, "textures/test/opaque");
    assert!(
        cache
            .load_or_generate_normal(
                &vfs,
                &mut images,
                "textures/test/opaque",
                src.as_ref(),
                MaterialClass::Generic,
                false,
            )
            .is_some()
    );
    assert!(cache.heights.is_empty());
    // Standalone height generation must populate only `heights`, not `normals`.
    assert!(
        cache
            .load_or_generate_height(&vfs, &mut images, "textures/test/cutout", None)
            .is_some()
    );
    assert!(cache.heights.contains_key("textures/test/cutout"));
    assert!(!cache.normals.contains_key("textures/test/cutout"));

    // Fog-only shaders never cast shadows (#358).
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        "textures/test/fogvol\n{\n\tsurfaceparm fog\n\tfogparms ( 0.5 0.5 0.5 ) 512\n}\n",
    );
    let fog_def = lib.get_or_default("textures/test/fogvol");
    assert!(is_fog_only_shader(&fog_def));
    assert!(should_skip_shadow_caster(&fog_def, false));
}

#[test]
fn procedural_pbr_maps_are_only_built_for_lit_surfaces() {
    let vfs = temp_vfs(
        "pbr",
        &[("textures/test/a.png", png_bytes([120, 80, 40, 255]))],
    );
    let settings = RenderSettings::default();
    assert!(settings.profile().procedural_normals);
    let def = ShaderLibrary::default_for_texture("textures/test/a");
    let mut images = Assets::<Image>::default();
    let mut materials = Assets::<Q3EnhancedMaterial>::default();
    let mut animations = Q3MaterialAnimations::default();
    let mut cache = TextureCache::default();

    // Without a lightmap the default shader is vertex-lit, i.e. drawn unlit.
    let unlit = build_shader_material(
        &def,
        false,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    assert_eq!(
        cache.normals.len() + cache.roughness.len(),
        0,
        "no normal / roughness maps for unlit"
    );
    let mat = materials.get(&unlit).expect("unlit material");
    assert!(mat.base.unlit);
    assert!(mat.base.normal_map_texture.is_none());
    assert!(mat.base.metallic_roughness_texture.is_none());
    // Scalars match what the (never sampled) maps implied.
    assert_eq!(mat.base.perceptual_roughness, 1.0);

    let lit = build_shader_material(
        &def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    // Default generic matte texture gets a procedural normal map and uses scalar roughness
    // (skipping redundant procedural ORM allocation on matte dielectrics).
    assert_eq!(cache.normals.len() + cache.roughness.len(), 1);
    let mat = materials.get(&lit).expect("lit material");
    assert!(!mat.base.unlit);
    assert!(mat.base.normal_map_texture.is_some());
    assert!(mat.base.metallic_roughness_texture.is_none());
}

#[test]
fn staged_images_upload_under_their_reserved_handles() {
    let mut images = Assets::<Image>::default();
    let mut staged = StagedImages::new(&images);
    let handle = staged.add_image(create_missing_texture_image());
    assert_eq!(staged.len(), 1);
    assert!(images.get(&handle).is_none());
    staged.commit(&mut images);
    assert!(images.get(&handle).is_some());
}

#[test]
fn background_map_load_publishes_map_and_evicts_previous_map_textures() {
    use bevy::asset::AssetPlugin;
    let vfs = temp_vfs(
        "async",
        &[
            (
                "maps/one.bsp",
                synthetic_bsp_bytes("textures/test/one", true),
            ),
            (
                "maps/two.bsp",
                synthetic_bsp_bytes("textures/test/two", true),
            ),
            ("textures/test/one.png", png_bytes([200, 30, 30, 255])),
            ("textures/test/two.png", png_bytes([30, 200, 30, 255])),
        ],
    );
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Mesh>()
        .init_asset::<Q3EnhancedMaterial>()
        .init_asset::<StandardMaterial>()
        .init_asset::<crate::render::light_beams::LightBeamMaterial>()
        .add_message::<LoadMapRequest>()
        .insert_resource(MapVfsResource {
            vfs: Arc::clone(&vfs),
            shaders: Arc::new(ShaderLibrary::default()),
        })
        .init_resource::<RenderSettings>()
        .init_resource::<RenderCvarState>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<TextureCache>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<GlobalAmbientLight>()
        .init_resource::<DirectionalLightShadowMap>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<MapLoadState>()
        .add_systems(
            Update,
            (
                handle_load_map_requests_system,
                evict_stale_map_textures_system,
            )
                .chain(),
        );
    app.update();

    let wait_for = |app: &mut App, map: &str| {
        for _ in 0..1000 {
            app.update();
            if app
                .world()
                .resource::<LoadedMapAssets>()
                .map_name
                .as_deref()
                == Some(map)
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("background load of {map} never completed");
    };
    let flags = TextureLoadFlags::default();
    let cached = |app: &App, path: &str| {
        app.world()
            .resource::<TextureCache>()
            .cached_diffuse_dims(path, false, flags)
            .is_some()
    };

    let requested = app.world().read_change_tick();
    app.world_mut().write_message(LoadMapRequest::new("one"));
    wait_for(&mut app, "one");
    {
        let world = app.world();
        let loaded = world.resource_ref::<LoadedMapAssets>();
        // `finish_loading_system`'s contract: changed after the request tick.
        assert!(
            loaded
                .last_changed()
                .is_newer_than(requested, world.read_change_tick())
        );
        assert!(loaded.bsp.is_some());
        assert!(loaded.clip.is_some(), "clip map built off the main thread");
        assert!(!loaded.lightmaps.is_empty());
        assert!(!world.resource::<MapLoadState>().is_loading());
    }
    assert!(cached(&app, "textures/test/one"));
    let batches = app
        .world_mut()
        .query_filtered::<&Mesh3d, With<MapEntity>>()
        .iter(app.world())
        .count();
    assert!(batches > 0, "world batches spawned");

    app.world_mut().write_message(LoadMapRequest::new("two"));
    wait_for(&mut app, "two");
    for _ in 0..12 {
        app.update();
    }
    assert!(cached(&app, "textures/test/two"));
    assert!(
        !cached(&app, "textures/test/one"),
        "the previous map's textures are evicted once its materials are dropped"
    );

    // A missing map never replaces the loaded one.
    app.world_mut().write_message(LoadMapRequest::new("absent"));
    for _ in 0..20 {
        app.update();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(
        app.world()
            .resource::<LoadedMapAssets>()
            .map_name
            .as_deref(),
        Some("two")
    );
}

#[test]
fn opaque_world_batches_cast_sun_shadows_through_merged_depth_only_casters() {
    use bevy::asset::AssetPlugin;
    let shader_script = b"textures/test/fence\n{\n\t{\n\t\tmap textures/test/fence.png\n\t\talphaFunc GE128\n\t\tdepthWrite\n\t}\n\t{\n\t\tmap $lightmap\n\t\tblendFunc filter\n\t\tdepthFunc equal\n\t}\n}\n"
        .to_vec();
    let vfs = temp_vfs(
        "sun_casters",
        &[
            (
                "maps/solid.bsp",
                synthetic_bsp_bytes("textures/test/solid", true),
            ),
            (
                "maps/fence.bsp",
                synthetic_bsp_bytes("textures/test/fence", true),
            ),
            ("scripts/test.shader", shader_script),
            ("textures/test/solid.png", png_bytes([200, 30, 30, 255])),
            ("textures/test/fence.png", png_bytes([30, 200, 30, 128])),
        ],
    );
    let shaders = Arc::new(ShaderLibrary::load_from_vfs(&vfs));
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Mesh>()
        .init_asset::<Q3EnhancedMaterial>()
        .init_asset::<StandardMaterial>()
        .init_asset::<crate::render::light_beams::LightBeamMaterial>()
        .add_message::<LoadMapRequest>()
        .insert_resource(MapVfsResource {
            vfs: Arc::clone(&vfs),
            shaders,
        })
        .init_resource::<RenderSettings>()
        .init_resource::<RenderCvarState>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<TextureCache>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<GlobalAmbientLight>()
        .init_resource::<DirectionalLightShadowMap>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<MapLoadState>()
        .add_systems(Update, handle_load_map_requests_system);
    app.update();
    let load = |app: &mut App, map: &str| {
        app.world_mut().write_message(LoadMapRequest::new(map));
        for _ in 0..1000 {
            app.update();
            if app
                .world()
                .resource::<LoadedMapAssets>()
                .map_name
                .as_deref()
                == Some(map)
            {
                // Spawn commands of the commit frame are applied by now.
                app.update();
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("background load of {map} never completed");
    };

    // Opaque: the per-material batches skip the CSM passes; one position-only caster per
    // cell, on the sun-only layer, with a plain (material-less depth) StandardMaterial.
    load(&mut app, "solid");
    let world = app.world_mut();
    let batches: Vec<bool> = world
        .query_filtered::<Has<NotShadowCaster>, With<MeshMaterial3d<Q3EnhancedMaterial>>>()
        .iter(world)
        .collect();
    assert!(!batches.is_empty());
    assert!(
        batches.iter().all(|&skip| skip),
        "world batches leave CSM to the caster"
    );
    let casters: Vec<(
        RenderLayers,
        Handle<Mesh>,
        Handle<StandardMaterial>,
        bool,
        bool,
    )> = world
        .query_filtered::<(
            &RenderLayers,
            &Mesh3d,
            &MeshMaterial3d<StandardMaterial>,
            Has<NotShadowCaster>,
            Has<PvsCluster>,
        ), With<SunShadowCasterBatch>>()
        .iter(world)
        .map(|(l, m, mat, n, pvs)| (l.clone(), m.0.clone(), mat.0.clone(), n, pvs))
        .collect();
    assert_eq!(casters.len(), 1, "the synthetic map is one spatial cell");
    let (layers, mesh, material, not_caster, has_pvs) = &casters[0];
    assert!(!not_caster);
    assert!(!has_pvs, "sun shadow casters must not be camera-PVS-culled");
    assert_eq!(*layers, RenderLayers::layer(SUN_SHADOW_CASTER_LAYER));
    assert!(
        !layers.intersects(&all_scene_layers()),
        "no camera draws the caster"
    );
    assert!(super::super::lighting::sun_render_layers().intersects(layers));
    let mesh = world
        .resource::<Assets<Mesh>>()
        .get(mesh)
        .expect("caster mesh");
    assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_none());
    assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_none());
    assert!(mesh.indices().is_some_and(|i| i.len() >= 3));
    let material = world
        .resource::<Assets<StandardMaterial>>()
        .get(material)
        .expect("caster material");
    assert_eq!(material.alpha_mode, AlphaMode::Opaque);
    assert!(
        material.cull_mode.is_none() && material.double_sided,
        "sun shadow casters render two-sided so interior ceilings block sunlight"
    );
    assert!(material.base_color_texture.is_none());

    // Alpha-tested: keeps casting cut-out shadows with its own material, no merged caster.
    load(&mut app, "fence");
    let world = app.world_mut();
    let batches: Vec<bool> = world
        .query_filtered::<Has<NotShadowCaster>, With<MeshMaterial3d<Q3EnhancedMaterial>>>()
        .iter(world)
        .collect();
    assert!(!batches.is_empty());
    assert!(
        batches.iter().all(|&skip| !skip),
        "alpha-tested batches cast themselves"
    );
    assert_eq!(
        world
            .query_filtered::<(), With<SunShadowCasterBatch>>()
            .iter(world)
            .count(),
        0
    );
}

#[test]
fn shadow_caster_shares_seam_vertices_without_changing_winding() {
    let mut caster = ShadowCasterBuilder::default();
    for (positions, indices) in [
        (
            vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![0, 1, 2],
        ),
        (
            vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
            vec![2, 1, 0],
        ),
    ] {
        caster.append_batch(&MeshBatchBuilder {
            positions,
            indices,
            ..Default::default()
        });
    }
    let mesh = caster.build_mesh();
    assert_eq!(mesh.count_vertices(), 4);
    let indices: Vec<_> = mesh.indices().expect("indices").iter().collect();
    assert_eq!(indices, [0, 1, 2, 3, 1, 0]);
}

#[test]
fn shadow_caster_builder_rebases_indices() {
    let a = MeshBatchBuilder {
        positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        indices: vec![0, 1, 2],
        ..Default::default()
    };
    let b = MeshBatchBuilder {
        positions: vec![[0.0, 0.0, 5.0], [1.0, 0.0, 5.0], [0.0, 1.0, 5.0]],
        indices: vec![2, 1, 0],
        ..Default::default()
    };
    let mut caster = ShadowCasterBuilder::default();
    caster.append_batch(&a);
    caster.append_batch(&b);
    let mesh = caster.build_mesh();
    assert_eq!(mesh.count_vertices(), 6);
    let indices: Vec<usize> = mesh.indices().expect("indices").iter().collect();
    assert_eq!(indices, vec![0, 1, 2, 5, 4, 3]);
    assert!(matches!(mesh.indices(), Some(Indices::U16(_))));
    assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
}

#[test]
fn pom_height_maps_are_only_built_while_pom_is_on_and_lazily_after() {
    let vfs = temp_vfs(
        "pom_gate",
        &[(
            "textures/test/stone_wall.png",
            png_bytes([150, 120, 90, 255]),
        )],
    );
    let settings = RenderSettings::default();
    let def = ShaderLibrary::default_for_texture("textures/test/stone_wall");
    let mut images = Assets::<Image>::default();
    let mut materials = Assets::<Q3EnhancedMaterial>::default();
    let mut animations = Q3MaterialAnimations::default();

    // POM off (default, Visual Lab off): the eligible wall gets no height map, nothing is
    // decoded for it, and it is remembered for lazy generation.
    let mut cache = TextureCache::default();
    assert!(!cache.pom_heights());
    let wall = build_shader_material(
        &def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    let mat = materials.get(&wall).expect("wall");
    assert_ne!(
        mat.extension.params.exp_info.z & super::super::material::Q3_META_ALLOW_POM,
        0
    );
    assert!(mat.extension.height_texture.is_none());
    assert!(
        cache.heights.is_empty(),
        "no height map generated with POM off"
    );
    assert_eq!(cache.pending_pom_heights(), 1);
    // Dynamic models are never POM candidates.
    let _model = build_model_shader_material(
        &def,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    assert_eq!(cache.pending_pom_heights(), 1);

    // Toggled on mid-map: generated lazily within the per-frame budget.
    assert_eq!(
        cache.generate_pending_pom_heights(&vfs, &mut images, &mut materials, 0),
        0
    );
    assert_eq!(
        cache.pending_pom_heights(),
        1,
        "zero budget generates nothing"
    );
    assert_eq!(
        cache.generate_pending_pom_heights(&vfs, &mut images, &mut materials, 4),
        1
    );
    assert!(
        materials
            .get(&wall)
            .unwrap()
            .extension
            .height_texture
            .is_some()
    );
    assert_eq!(cache.pending_pom_heights(), 0);
    assert!(
        cache.pom_heights(),
        "later materials get heights at build time"
    );

    // POM on at map load: heights are built with the material, nothing pending.
    let mut cache = TextureCache::default();
    cache.set_pom_heights(true);
    let wall = build_shader_material(
        &def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    assert!(
        materials
            .get(&wall)
            .unwrap()
            .extension
            .height_texture
            .is_some()
    );
    assert_eq!(cache.pending_pom_heights(), 0);

    // A new map generation forgets candidates of the previous map.
    let mut cache = TextureCache::default();
    let _ = build_shader_material(
        &def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    assert_eq!(cache.pending_pom_heights(), 1);
    cache.begin_map_generation();
    assert_eq!(cache.pending_pom_heights(), 0);
}

/// One-node / two-leaf collision BSP holding `patches` (`(control points, width, height)`)
/// in worldspawn, like the physics crate's test builder.
fn patch_bsp(patches: &[(Vec<glam::Vec3>, i32, i32)]) -> BspMap {
    use etgold_bsp::{
        BspDrawVert, BspHeader, BspLeaf, BspModel, BspNode, BspPlane, BspShader, BspVisData,
        LightGrid, LumpDirEntry,
    };
    let mut draw_verts = Vec::new();
    let mut faces = Vec::new();
    for (ctrl, w, h) in patches {
        let first_vert = draw_verts.len() as i32;
        for (i, &p) in ctrl.iter().enumerate() {
            draw_verts.push(BspDrawVert {
                position: p,
                uv0: glam::Vec2::new((i as i32 % w) as f32, (i as i32 / w) as f32),
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::Z,
                color: [255; 4],
            });
        }
        faces.push(BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Patch,
            first_vert,
            num_verts: ctrl.len() as i32,
            first_index: 0,
            num_indexes: 0,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
            patch_width: *w,
            patch_height: *h,
        });
    }
    let n = faces.len() as i32;
    let leaf = |mins: [i32; 3], maxs: [i32; 3], cluster| BspLeaf {
        cluster,
        area: 0,
        mins,
        maxs,
        first_leaf_face: 0,
        num_leaf_faces: n,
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
        shaders: vec![BspShader {
            name: "textures/test/arch".to_owned(),
            surface_flags: 0,
            content_flags: 1,
        }],
        planes: vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }],
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-4096; 3],
            maxs: [4096; 3],
        }],
        leaves: vec![
            leaf([0, -4096, -4096], [4096; 3], 0),
            leaf([-4096; 3], [0, 4096, 4096], 1),
        ],
        leaf_faces: (0..n).collect(),
        leaf_brushes: Vec::new(),
        models: vec![BspModel {
            mins: glam::Vec3::splat(-4096.0),
            maxs: glam::Vec3::splat(4096.0),
            first_face: 0,
            num_faces: n,
            first_brush: 0,
            num_brushes: 0,
        }],
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts,
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces,
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    }
}

/// 5x5 control grid over `[x0, x0 + 128] x [0, 128]` with heights `zc[col] + zr[row]`.
fn dome_ctrl(x0: f32, zc: [f32; 5], zr: [f32; 5]) -> Vec<glam::Vec3> {
    let mut ctrl = Vec::with_capacity(25);
    for (r, &dz) in zr.iter().enumerate() {
        for (c, &cz) in zc.iter().enumerate() {
            ctrl.push(glam::Vec3::new(
                x0 + c as f32 * 32.0,
                r as f32 * 32.0,
                cz + dz,
            ));
        }
    }
    ctrl
}

#[test]
fn patch_render_tessellation_tracks_unchanged_clipmap_collision_at_every_tier() {
    use etgold_physics::MASK_SOLID;
    let bsp = patch_bsp(&[(
        dome_ctrl(
            8.0,
            [0.0, 40.0, 48.0, 40.0, 0.0],
            [0.0, 16.0, 24.0, 16.0, 0.0],
        ),
        5,
        5,
    )]);
    // Collision is built from the BSP alone: identical whatever r_expPatchSubdivisions is.
    let clip = ClipMap::from_bsp(&bsp);
    assert_eq!(clip.patch_count(), 1);
    // Point probes nudged off the exact facet vertices / edges a render vertex can share
    // (an infinitely thin ray along a shared facet edge may slip between the facets).
    let collide_z = |x: f32, y: f32| {
        let (x, y) = (x + 0.07, y + 0.05);
        let tr = clip.box_trace(
            glam::Vec3::new(x, y, 256.0),
            glam::Vec3::new(x, y, -64.0),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        (tr.fraction < 1.0).then_some(tr.end_pos.z)
    };

    let mut tiers_seen = Vec::new();
    let mut errors = Vec::new();
    for tier in 0..=2u8 {
        let level = adaptive_patch_subdivisions(&bsp, tier);
        tiers_seen.push(level);
        let patch = bsp.tessellate_face_adaptive(0, level).expect("tessellate");
        let mut max_err = 0.0_f32;
        let mut probed = 0;
        for v in &patch.vertices {
            // Skip the outer rim, where a vertical probe grazes the patch boundary.
            let p = v.position;
            if p.x < 10.0 || p.x > 134.0 || p.y < 2.0 || p.y > 126.0 {
                continue;
            }
            let Some(z) = collide_z(p.x, p.y) else {
                panic!("tier {tier}: no collision hit under render vertex {p:?}");
            };
            max_err = max_err.max((z - p.z).abs());
            probed += 1;
        }
        assert!(probed > 10, "tier {tier}: probed {probed}");
        errors.push(max_err);
    }
    // Render vertices lie on the exact Bezier surface; stock collision facets approximate it
    // (`CM_GeneratePatchCollide` only subdivides while a curve bulges >= 16 units from its
    // chord). Higher render tiers stay within that stock tolerance and never diverge from
    // collision more than the stock render tessellation already does.
    for (tier, &err) in errors.iter().enumerate() {
        assert!(err < 16.0, "tier {tier}: render vs clip {err}");
        assert!(
            err <= errors[0] + 1.0,
            "tier {tier} diverges further than stock: {err} vs {}",
            errors[0]
        );
    }
    // Tiers actually change render density (1.5x / 2x of the stock level).
    assert_eq!(tiers_seen[0], DEFAULT_PATCH_SUBDIVISIONS);
    assert!(tiers_seen[1] > tiers_seen[0] && tiers_seen[2] > tiers_seen[1]);

    // And the collision answer is bit-identical after building every render tier.
    let again = ClipMap::from_bsp(&bsp);
    for (x, y) in [(40.0, 40.0), (72.0, 64.0), (100.0, 90.0)] {
        let a = clip.box_trace(
            glam::Vec3::new(x, y, 256.0),
            glam::Vec3::new(x, y, -64.0),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        let b = again.box_trace(
            glam::Vec3::new(x, y, 256.0),
            glam::Vec3::new(x, y, -64.0),
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert_eq!(a.end_pos, b.end_pos);
        assert_eq!(a.plane_normal, b.plane_normal);
    }
}

/// Distance from `p` to the polyline through `pts` (sorted along Y).
fn polyline_distance(p: glam::Vec3, pts: &[glam::Vec3]) -> f32 {
    pts.windows(2)
        .map(|s| {
            let (a, b) = (s[0], s[1]);
            let ab = b - a;
            let t = ((p - a).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
            (a + ab * t - p).length()
        })
        .fold(f32::INFINITY, f32::min)
}

#[test]
fn adjacent_patches_stay_crack_free_on_shared_edges_at_every_tier() {
    // Shared edge at x = 136 (column 4 of A = column 0 of B).
    // (1) Curved shared edge: both patches curve along Y, A also along X, B is flat in X.
    let zr_curved = [0.0, 24.0, 32.0, 24.0, 0.0];
    let a = dome_ctrl(8.0, [0.0, 30.0, 36.0, 30.0, 10.0], zr_curved);
    let b = dome_ctrl(136.0, [10.0, 10.0, 10.0, 10.0, 10.0], zr_curved);
    // (2) Straight shared edge with mismatched per-row levels: A is curved along Y in its
    // interior (full V level) while B is a pure Y extrusion (V collapses to 1 segment).
    let a2 = {
        let mut c = dome_ctrl(8.0, [0.0, 30.0, 36.0, 30.0, 10.0], [0.0; 5]);
        for r in 0..5 {
            for col in 1..4 {
                c[r * 5 + col].z += [0.0, 20.0, 28.0, 20.0, 0.0][r];
            }
        }
        c
    };
    let b2 = dome_ctrl(136.0, [10.0, 20.0, 30.0, 40.0, 50.0], [0.0; 5]);

    for (label, pa, pb) in [("curved edge", a, b), ("straight edge", a2, b2)] {
        let bsp = patch_bsp(&[(pa, 5, 5), (pb, 5, 5)]);
        for tier in 0..=2u8 {
            let level = adaptive_patch_subdivisions(&bsp, tier);
            let ta = bsp.tessellate_face_adaptive(0, level).expect("A");
            let tb = bsp.tessellate_face_adaptive(1, level).expect("B");
            let edge = |t: &etgold_bsp::TessellatedPatch| {
                let mut e: Vec<glam::Vec3> = t
                    .vertices
                    .iter()
                    .map(|v| v.position)
                    .filter(|p| (p.x - 136.0).abs() < 1e-3)
                    .collect();
                e.sort_by(|p, q| p.y.total_cmp(&q.y));
                e
            };
            let (ea, eb) = (edge(&ta), edge(&tb));
            assert!(ea.len() >= 2 && eb.len() >= 2, "{label} tier {tier}");
            // Both ends coincide exactly, and every edge vertex of either patch lies on the
            // other's edge polyline: no T-junction gaps / cracks.
            assert!((ea[0] - eb[0]).length() < 1e-3);
            assert!((ea[ea.len() - 1] - eb[eb.len() - 1]).length() < 1e-3);
            for &p in &ea {
                let d = polyline_distance(p, &eb);
                assert!(
                    d < 1e-2,
                    "{label} tier {tier}: A vertex {p:?} off B edge by {d}"
                );
            }
            for &p in &eb {
                let d = polyline_distance(p, &ea);
                assert!(
                    d < 1e-2,
                    "{label} tier {tier}: B vertex {p:?} off A edge by {d}"
                );
            }
        }
    }
}

#[test]
fn pbr_sidecar_contracts_support_independent_m_ao_orm_and_pk3_packs() {
    use std::io::Write;
    let home = std::env::temp_dir().join(format!("etgold_bsp_pbr_sidecars_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let etmain_tex = home.join("etmain/textures/wood");
    let sidecar_root = home.join(crate::render::visual_lab::PBR_SIDECAR_SUBDIR);
    let sidecar_tex = sidecar_root.join("textures/wood");
    std::fs::create_dir_all(&etmain_tex).expect("etmain tex dir");
    std::fs::create_dir_all(&sidecar_tex).expect("sidecar tex dir");

    let save_png = |path: &std::path::Path, rgba: [u8; 4]| {
        let img = RgbaImage::from_pixel(4, 4, image::Rgba(rgba));
        img.save(path).expect("save png");
    };
    let encode_png = |rgba: [u8; 4]| -> Vec<u8> {
        let img = RgbaImage::from_pixel(4, 4, image::Rgba(rgba));
        let mut cur = std::io::Cursor::new(Vec::new());
        img.write_to(&mut cur, ImageFormat::Png)
            .expect("encode png");
        cur.into_inner()
    };

    for name in [
        "crate_m_only",
        "crate_ao_only",
        "crate_orm_only",
        "crate_orm_ao",
        "crate_pk3",
    ] {
        save_png(&etmain_tex.join(format!("{name}.png")), [140, 100, 70, 255]);
    }

    // Loose sidecars covering independent `_m`, `_ao`, `_orm`, and `_orm` + `_ao`.
    save_png(
        &sidecar_tex.join("crate_m_only_m.png"),
        [230, 230, 230, 255],
    );
    save_png(
        &sidecar_tex.join("crate_ao_only_ao.png"),
        [160, 160, 160, 255],
    );
    save_png(
        &sidecar_tex.join("crate_orm_only_orm.png"),
        [175, 110, 240, 255],
    );
    save_png(
        &sidecar_tex.join("crate_orm_ao_orm.png"),
        [200, 120, 235, 255],
    );
    save_png(&sidecar_tex.join("crate_orm_ao_ao.png"), [95, 95, 95, 255]);

    // Cosmetic PBR `.pk3` pack strictly outside VFS.
    let pbr_pak = home.join("etgold-packs/etgold-pbr/installed/z_pbr_test.pk3");
    std::fs::create_dir_all(pbr_pak.parent().expect("pak parent")).expect("pak dir");
    {
        let file = std::fs::File::create(&pbr_pak).expect("create pbr pk3");
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("textures/wood/crate_pk3_m.png", opts)
            .expect("start m");
        zw.write_all(&encode_png([215, 215, 215, 255]))
            .expect("write m");
        zw.start_file("textures/wood/crate_pk3_ao.png", opts)
            .expect("start ao");
        zw.write_all(&encode_png([140, 140, 140, 255]))
            .expect("write ao");
        zw.finish().expect("finish pbr pk3");
    }

    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&home, &home, "etmain")).expect("mount vfs");
    assert_eq!(
        vfs.is_pak_path_active(&pbr_pak),
        None,
        "cosmetic PBR .pk3 must never mount into VFS"
    );

    let settings = RenderSettings::with_preset(crate::render::presets::VisualPreset::EtGold);
    let mut cache = TextureCache::default();
    cache.configure_visual_lab(false, Some(sidecar_root));
    let mut images = Assets::<Image>::default();
    let mut materials = Assets::<Q3EnhancedMaterial>::default();
    let mut animations = Q3MaterialAnimations::default();

    // 1. `_m` alone (without `_r`) on heuristic-dielectric wood texture.
    let m_def = ShaderLibrary::default_for_texture("textures/wood/crate_m_only");
    assert!(m_def.pbr_hint.metallic <= 0.01);
    let m_mat_h = build_shader_material(
        &m_def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    let m_mat = materials.get(&m_mat_h).expect("m_only mat").clone();
    assert!(
        m_mat.base.metallic > 0.01,
        "authored `_m` on dielectric wood must keep metallic scalar non-zero"
    );
    assert!(m_mat.base.occlusion_texture.is_none());
    let mr_img = images
        .get(
            m_mat
                .base
                .metallic_roughness_texture
                .as_ref()
                .expect("mr texture"),
        )
        .expect("mr image");
    let mr_px = mr_img.data.as_ref().expect("mr data");
    assert!(mr_px[1] > 0, "procedural roughness G channel must remain");
    assert_eq!(mr_px[2], 230, "authored `_m` must populate B channel");

    // Second build hits cache and must still preserve `has_authored_metallic`.
    let m_mat_h2 = build_shader_material(
        &m_def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    assert!(materials.get(&m_mat_h2).expect("cached mat").base.metallic > 0.01);

    // 2. `_ao` alone binds `occlusion_texture` (`R8Unorm`) without changing metallic scalar.
    let ao_def = ShaderLibrary::default_for_texture("textures/wood/crate_ao_only");
    let ao_mat_h = build_shader_material(
        &ao_def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    let ao_mat = materials.get(&ao_mat_h).expect("ao_only mat");
    assert_eq!(ao_mat.base.metallic, 0.0);
    let ao_img = images
        .get(ao_mat.base.occlusion_texture.as_ref().expect("ao texture"))
        .expect("ao image");
    assert_eq!(ao_img.texture_descriptor.format, TextureFormat::R8Unorm);
    assert_eq!(ao_img.data.as_ref().expect("ao data")[0], 160);

    // 3. Packed `_orm` binds both MR and shared occlusion handle, gating metallic non-zero.
    let orm_def = ShaderLibrary::default_for_texture("textures/wood/crate_orm_only");
    let orm_mat_h = build_shader_material(
        &orm_def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    let orm_mat = materials.get(&orm_mat_h).expect("orm mat");
    assert!(orm_mat.base.metallic > 0.01);
    assert_eq!(
        orm_mat.base.occlusion_texture,
        orm_mat.base.metallic_roughness_texture
    );
    let orm_img = images
        .get(
            orm_mat
                .base
                .metallic_roughness_texture
                .as_ref()
                .expect("orm texture"),
        )
        .expect("orm image");
    assert_eq!(
        &orm_img.data.as_ref().expect("orm data")[..4],
        &[175, 110, 240, 255]
    );

    // 4. Explicit `_ao` overrides `_orm` R-channel for `occlusion_texture`.
    let orm_ao_def = ShaderLibrary::default_for_texture("textures/wood/crate_orm_ao");
    let orm_ao_mat_h = build_shader_material(
        &orm_ao_def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    let orm_ao_mat = materials.get(&orm_ao_mat_h).expect("orm+ao mat");
    assert_ne!(
        orm_ao_mat.base.occlusion_texture,
        orm_ao_mat.base.metallic_roughness_texture
    );
    let explicit_ao = images
        .get(
            orm_ao_mat
                .base
                .occlusion_texture
                .as_ref()
                .expect("explicit ao"),
        )
        .expect("explicit ao image");
    assert_eq!(
        explicit_ao.texture_descriptor.format,
        TextureFormat::R8Unorm
    );
    assert_eq!(explicit_ao.data.as_ref().expect("explicit ao data")[0], 95);

    // 5. Cosmetic `.pk3` PBR sidecars load cleanly without touching VFS pure state.
    let pk3_def = ShaderLibrary::default_for_texture("textures/wood/crate_pk3");
    let pk3_mat_h = build_shader_material(
        &pk3_def,
        true,
        &vfs,
        &settings,
        &mut cache,
        &mut images,
        &mut materials,
        &mut animations,
    );
    let pk3_mat = materials.get(&pk3_mat_h).expect("pk3 mat");
    assert!(pk3_mat.base.metallic > 0.01);
    let pk3_mr = images
        .get(
            pk3_mat
                .base
                .metallic_roughness_texture
                .as_ref()
                .expect("pk3 mr"),
        )
        .expect("pk3 mr img");
    assert_eq!(pk3_mr.data.as_ref().expect("pk3 mr data")[2], 215);
    let pk3_ao = images
        .get(pk3_mat.base.occlusion_texture.as_ref().expect("pk3 ao"))
        .expect("pk3 ao img");
    assert_eq!(pk3_ao.data.as_ref().expect("pk3 ao data")[0], 140);
    assert!(vfs.referenced_paks().is_empty());

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn bsp_planar_mesh_and_patch_faces_share_consistent_bevy_tangent_handedness() {
    use etgold_bsp::BspDrawVert;
    let v = |p: [f32; 3], uv: [f32; 2]| BspDrawVert {
        position: glam::Vec3::from_array(p),
        uv0: glam::Vec2::from_array(uv),
        uv1: glam::Vec2::ZERO,
        normal: glam::Vec3::Z,
        color: [255; 4],
    };

    // Planar / Mesh face facing +Z (Bevy +Y): +U = +X, +V = -Y (Bevy +Z), `-dP/dv = -Z`.
    let tri_verts = vec![
        v([0.0, 0.0, 0.0], [0.0, 1.0]),
        v([64.0, 0.0, 0.0], [1.0, 1.0]),
        v([64.0, 64.0, 0.0], [1.0, 0.0]),
    ];
    let (mut planar_bsp, mut planar_face) = mesh_face_map(tri_verts.clone(), vec![0, 1, 2]);
    planar_face.face_type = FaceType::Planar;
    planar_bsp.faces[0] = planar_face;

    let (mesh_bsp, mesh_face) = mesh_face_map(tri_verts, vec![0, 1, 2]);

    // 3x3 Bezier patch with the exact same spatial & UV orientation.
    let mut patch_verts = Vec::with_capacity(9);
    for r in 0..3 {
        for c in 0..3 {
            patch_verts.push(v(
                [c as f32 * 32.0, r as f32 * 32.0, 0.0],
                [c as f32 * 0.5, 1.0 - r as f32 * 0.5],
            ));
        }
    }
    let mut patch_bsp = two_cluster_map();
    let patch_face = BspFace {
        shader_num: 0,
        fog_num: -1,
        face_type: FaceType::Patch,
        first_vert: 0,
        num_verts: 9,
        first_index: 0,
        num_indexes: 0,
        lightmap_num: -1,
        lightmap_x: 0,
        lightmap_y: 0,
        lightmap_width: 0,
        lightmap_height: 0,
        lightmap_origin: glam::Vec3::ZERO,
        lightmap_vecs: [glam::Vec3::ZERO; 3],
        patch_width: 3,
        patch_height: 3,
    };
    patch_bsp.draw_verts = patch_verts;
    patch_bsp.faces = vec![patch_face];

    for (label, bsp, face) in [
        ("planar", &planar_bsp, &planar_face),
        ("mesh", &mesh_bsp, &mesh_face),
        ("patch", &patch_bsp, &patch_face),
    ] {
        let mut builder = MeshBatchBuilder {
            want_tangents: true,
            ..MeshBatchBuilder::default()
        };
        builder.append_face(bsp, 0, face);
        let built = builder.build_mesh();
        let Some(VertexAttributeValues::Float32x4(tangents)) =
            built.attribute(Mesh::ATTRIBUTE_TANGENT)
        else {
            panic!("{label}: expected ATTRIBUTE_TANGENT");
        };
        assert!(!tangents.is_empty());
        for &t in tangents {
            let dir = Vec3::new(t[0], t[1], t[2]);
            assert!((dir.length() - 1.0).abs() < 1e-4, "{label}: {t:?}");
            assert!(dir.dot(Vec3::Y).abs() < 1e-4, "{label}: {t:?}");
            assert!(dir.dot(Vec3::X) > 0.99, "{label}: T should align +X: {t:?}");
            let bitangent = Vec3::Y.cross(dir) * t[3];
            assert!(
                bitangent.dot(Vec3::NEG_Z) > 0.99,
                "{label}: B = w*(N×T) must align with -dP/dv (-Z), got {bitangent:?} (w={})",
                t[3]
            );
        }
    }

    // Degenerate zero-UV planar face still produces valid finite orthogonal fallback tangents.
    let degen_verts = vec![
        v([0.0, 0.0, 0.0], [0.0, 0.0]),
        v([64.0, 0.0, 0.0], [0.0, 0.0]),
        v([64.0, 64.0, 0.0], [0.0, 0.0]),
    ];
    let (degen_bsp, degen_face) = mesh_face_map(degen_verts, vec![0, 1, 2]);
    let mut degen_builder = MeshBatchBuilder {
        want_tangents: true,
        ..MeshBatchBuilder::default()
    };
    degen_builder.append_face(&degen_bsp, 0, &degen_face);
    let degen_mesh = degen_builder.build_mesh();
    let Some(VertexAttributeValues::Float32x4(d_tangents)) =
        degen_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
    else {
        panic!("degenerate planar face must still emit fallback tangents");
    };
    for &t in d_tangents {
        let dir = Vec3::new(t[0], t[1], t[2]);
        assert!(dir.is_finite() && t[3].is_finite());
        assert!((dir.length() - 1.0).abs() < 1e-4);
        assert!(dir.dot(Vec3::Y).abs() < 1e-4);
        assert!((t[3].abs() - 1.0).abs() < 1e-4);
    }
}

#[test]
fn commit_staged_images_budget_spreads_uploads_across_frames() {
    use bevy::render::render_resource::{Extent3d, TextureDimension};

    let mut images = Assets::<Image>::default();
    let mut staged = StagedImages::new(&images);
    let make_4k_image = || {
        Image::new_fill(
            Extent3d {
                width: 32,
                height: 32,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &[128, 64, 32, 255],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        )
    };
    let handles: Vec<Handle<Image>> = (0..5).map(|_| staged.add_image(make_4k_image())).collect();
    assert_eq!(staged_images_total_bytes(&staged), 5 * 4096);

    // 7 KiB/frame budget commits 2 + 2 + 1 images across 3 frames instead of all 5 at once.
    let mut frames = 0usize;
    let mut per_frame_counts = Vec::new();
    while !staged.is_empty() {
        let (count, _) = commit_staged_images_budget(&mut staged, &mut images, 7 * 1024);
        per_frame_counts.push(count);
        frames += 1;
    }
    assert_eq!(frames, 3);
    assert_eq!(per_frame_counts, vec![2, 2, 1]);
    for handle in &handles {
        assert!(images.get(handle).is_some());
    }

    // Even when a single image exceeds the frame budget, at least one image commits per frame.
    let oversized = staged.add_image(make_4k_image());
    let (count, bytes) = commit_staged_images_budget(&mut staged, &mut images, 1024);
    assert_eq!(count, 1);
    assert_eq!(bytes, 4096);
    assert!(staged.is_empty());
    assert!(images.get(&oversized).is_some());
}

#[test]
fn tinted_glass_projections_reuses_staged_rgba_without_vfs_reread() {
    use std::borrow::Cow;
    use std::collections::HashMap;

    use bevy::asset::AssetId;
    use bevy::render::render_resource::{Extent3d, TextureDimension};
    use etgold_bsp::{
        BspBrush, BspBrushSide, BspDrawVert, BspHeader, BspLeaf, BspModel, BspNode, BspPlane,
        BspShader, BspVisData, LightGrid, LumpDirEntry,
    };
    use etgold_physics::CONTENTS_SOLID;

    let planes = vec![
        BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        },
        BspPlane {
            normal: glam::Vec3::X,
            dist: 2048.0,
        },
        BspPlane {
            normal: -glam::Vec3::X,
            dist: 2048.0,
        },
        BspPlane {
            normal: glam::Vec3::Y,
            dist: 2048.0,
        },
        BspPlane {
            normal: -glam::Vec3::Y,
            dist: 2048.0,
        },
        BspPlane {
            normal: glam::Vec3::Z,
            dist: 0.0,
        },
        BspPlane {
            normal: -glam::Vec3::Z,
            dist: 32.0,
        },
    ];
    let brush_sides: Vec<BspBrushSide> = (1..=6)
        .map(|plane_num| BspBrushSide {
            plane_num,
            shader_num: 0,
        })
        .collect();
    let draw_verts: Vec<BspDrawVert> = [
        glam::Vec3::new(160.0, -32.0, 64.0),
        glam::Vec3::new(160.0, 32.0, 64.0),
        glam::Vec3::new(160.0, 32.0, 192.0),
        glam::Vec3::new(160.0, -32.0, 192.0),
    ]
    .into_iter()
    .map(|position| BspDrawVert {
        position,
        uv0: glam::Vec2::ZERO,
        uv1: glam::Vec2::ZERO,
        normal: glam::Vec3::X,
        color: [255; 4],
    })
    .collect();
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
        shaders: vec![
            BspShader {
                name: "textures/stone/floor".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_SOLID as i32,
            },
            BspShader {
                name: "textures/glass/stained_blue".to_owned(),
                surface_flags: 0,
                content_flags: 0,
            },
            BspShader {
                name: "textures/skies/test_sun".to_owned(),
                surface_flags: 0,
                content_flags: 0,
            },
        ],
        planes,
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-2560, -2560, -2560],
            maxs: [2560, 2560, 2560],
        }],
        leaves: vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [0, -2560, -2560],
                maxs: [2560, 2560, 2560],
                first_leaf_face: 0,
                num_leaf_faces: 1,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
            BspLeaf {
                cluster: 1,
                area: 0,
                mins: [-2560, -2560, -2560],
                maxs: [0, 2560, 2560],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
        ],
        leaf_faces: vec![0],
        leaf_brushes: vec![0],
        models: vec![BspModel {
            mins: glam::Vec3::splat(-2048.0),
            maxs: glam::Vec3::splat(2048.0),
            first_face: 0,
            num_faces: 1,
            first_brush: 0,
            num_brushes: 1,
        }],
        brushes: vec![BspBrush {
            first_side: 0,
            num_sides: 6,
            shader_num: 0,
        }],
        brush_sides,
        draw_verts,
        draw_indexes: vec![0, 1, 2, 0, 2, 3],
        fogs: Vec::new(),
        faces: vec![BspFace {
            shader_num: 1,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert: 0,
            num_verts: 4,
            first_index: 0,
            num_indexes: 6,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::Y, glam::Vec3::Z, glam::Vec3::X],
            patch_width: 0,
            patch_height: 0,
        }],
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    let clip = ClipMap::from_bsp(&bsp);
    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        textures/glass/stained_blue
        {
            surfaceparm glass
            surfaceparm trans
            {
                map textures/glass/stained_blue.tga
                blendFunc blend
            }
        }
        textures/skies/test_sun
        {
            surfaceparm sky
            q3map_sun 1 1 1 200 0 45
        }
        "#,
    );
    let shader_defs: Vec<Cow<'_, ShaderDef>> = bsp
        .shaders
        .iter()
        .map(|s| shaders.get_or_default_cow(&s.name))
        .collect();

    // Empty VFS (no `stained_blue.tga` on disk): proves projection uses staged RGBA directly.
    let empty_vfs = temp_vfs("tinted_glass_staged_only", &[]);
    let images = Assets::<Image>::default();
    let mut staged = StagedImages::new(&images);
    let blue_handle = staged.add_image(Image::new_fill(
        Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        &[20, 80, 240, 128],
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    ));
    let mut glass_ids: HashMap<usize, AssetId<Image>> = HashMap::new();
    glass_ids.insert(1, blue_handle.id());

    let proj = tinted_glass_projections(
        &bsp,
        &clip,
        &shaders,
        &shader_defs,
        &empty_vfs,
        &glass_ids,
        &staged,
    );
    assert_eq!(proj.surface_count, 1);
    assert_eq!(proj.specs.len(), 1);
    assert!(proj.specs[0].tint_linear.z > proj.specs[0].tint_linear.x);

    // Without staged RGBA on the empty VFS, no tint can be resolved.
    let missing = tinted_glass_projections(
        &bsp,
        &clip,
        &shaders,
        &shader_defs,
        &empty_vfs,
        &HashMap::new(),
        &staged,
    );
    assert_eq!(missing.surface_count, 0);
}

#[test]
fn collect_shared_stage_textures_deduplicates_shared_secondary_layers() {
    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        textures/test/a
        {
            {
                map textures/test/a_base.tga
            }
            {
                map textures/shared/envmap.tga
                blendFunc add
            }
        }
        textures/test/b
        {
            {
                map textures/test/b_base.tga
            }
            {
                map textures/shared/envmap.tga
                blendFunc add
            }
            {
                map textures/test/b_only.tga
                blendFunc blend
            }
        }
        textures/test/c
        {
            {
                map textures/test/c_base.tga
            }
            {
                map textures/shared/envmap.tga
                blendFunc add
            }
        }
        "#,
    );
    let def_a = shaders.get("textures/test/a").expect("shader a");
    let def_b = shaders.get("textures/test/b").expect("shader b");
    let def_c = shaders.get("textures/test/c").expect("shader c");
    assert_ne!(
        shader_texture_group_key(Some(def_a)),
        shader_texture_group_key(Some(def_b))
    );
    let entries = [(0, def_a, true), (1, def_b, true), (2, def_c, true)];
    let shared = collect_shared_stage_textures(entries);
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].path, "textures/shared/envmap");
    assert!(!shared[0].clamped);
    assert!(shared[0].allow_streaming);
}

#[test]
fn static_bsp_and_inline_meshes_use_render_world_while_deforming_retain_main_world() {
    use std::borrow::Cow;
    use std::collections::BTreeSet;

    use etgold_bsp::{BspDrawVert, BspModel, BspShader};

    let mut bsp = two_cluster_map();
    bsp.shaders = vec![
        BspShader {
            name: "textures/test/static_wall".to_owned(),
            surface_flags: 0,
            content_flags: 0,
        },
        BspShader {
            name: "textures/test/wave_banner".to_owned(),
            surface_flags: 0,
            content_flags: 0,
        },
    ];
    let tri = |x_off: f32| {
        [
            glam::Vec3::new(x_off, 0.0, 0.0),
            glam::Vec3::new(x_off + 64.0, 0.0, 0.0),
            glam::Vec3::new(x_off + 64.0, 64.0, 0.0),
        ]
        .into_iter()
        .map(|position| BspDrawVert {
            position,
            uv0: glam::Vec2::ZERO,
            uv1: glam::Vec2::ZERO,
            normal: glam::Vec3::Z,
            color: [255; 4],
        })
    };
    for idx in 0..4 {
        bsp.draw_verts.extend(tri(idx as f32 * 100.0));
        bsp.draw_indexes.extend_from_slice(&[0, 1, 2]);
    }
    let make_face = |shader_num: i32, idx: i32| BspFace {
        shader_num,
        fog_num: -1,
        face_type: FaceType::Planar,
        first_vert: idx * 3,
        num_verts: 3,
        first_index: idx * 3,
        num_indexes: 3,
        lightmap_num: -1,
        lightmap_x: 0,
        lightmap_y: 0,
        lightmap_width: 0,
        lightmap_height: 0,
        lightmap_origin: glam::Vec3::ZERO,
        lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
        patch_width: 0,
        patch_height: 0,
    };
    bsp.faces = vec![
        make_face(0, 0),
        make_face(1, 1),
        make_face(0, 2),
        make_face(1, 3),
    ];
    bsp.models = vec![
        BspModel {
            mins: glam::Vec3::ZERO,
            maxs: glam::Vec3::splat(256.0),
            first_face: 0,
            num_faces: 2,
            first_brush: 0,
            num_brushes: 0,
        },
        BspModel {
            mins: glam::Vec3::ZERO,
            maxs: glam::Vec3::splat(64.0),
            first_face: 2,
            num_faces: 2,
            first_brush: 0,
            num_brushes: 0,
        },
    ];

    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        textures/test/wave_banner
        {
            deformVertexes wave 64 sin 0 4 0 1
            {
                map textures/test/wave_banner.tga
            }
        }
        "#,
    );
    let shader_defs: Vec<Cow<'_, ShaderDef>> = bsp
        .shaders
        .iter()
        .map(|s| shaders.get_or_default_cow(&s.name))
        .collect();
    let lightmaps = crate::render::lighting::MapLightmaps::default();
    let ctx = BatchContext {
        bsp: &bsp,
        shader_defs: &shader_defs,
        lightmaps: &lightmaps,
        overbright: 1.0,
        patch_subdivisions: DEFAULT_PATCH_SUBDIVISIONS,
        want_tangents: false,
        parallel_workers: 1,
    };
    let face_clusters = vec![BTreeSet::from([0]); 4];

    let world = prepare_world(&ctx, &face_clusters, 1.0, 0);
    let static_world = world
        .batches
        .iter()
        .find(|b| b.shader_idx == 0)
        .expect("static world batch");
    let deform_world = world
        .batches
        .iter()
        .find(|b| b.shader_idx == 1)
        .expect("deforming world batch");
    assert!(static_world.deform.is_none());
    assert_eq!(
        static_world.mesh.asset_usage,
        RenderAssetUsages::RENDER_WORLD
    );
    assert!(deform_world.deform.is_some());
    assert_eq!(
        deform_world.mesh.asset_usage,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD
    );

    let mut material_keys = world.material_keys;
    let inline = prepare_inline_models(&ctx, &mut material_keys);
    let parts = inline
        .iter()
        .find(|(idx, _)| *idx == 1)
        .map(|(_, parts)| parts)
        .expect("inline model *1");
    let static_inline = parts
        .iter()
        .find(|p| !p.shadow_only && p.shader_idx == 0)
        .expect("static inline part");
    let deform_inline = parts
        .iter()
        .find(|p| !p.shadow_only && p.shader_idx == 1)
        .expect("deforming inline part");
    assert!(static_inline.deform.is_none());
    assert_eq!(
        static_inline.mesh.asset_usage,
        RenderAssetUsages::RENDER_WORLD
    );
    assert!(deform_inline.deform.is_some());
    assert_eq!(
        deform_inline.mesh.asset_usage,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD
    );
}

#[test]
fn shader_library_cache_reuses_arc_across_rescoped_vfs_and_misses_on_shader_pak_change() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let pid = std::process::id();
    let root = std::env::temp_dir().join(format!("etgold-shader-cache-{pid}"));
    let _ = std::fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    std::fs::create_dir_all(&etmain).unwrap();

    let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
        let file = std::fs::File::create(etmain.join(name)).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(entry, bytes) in entries {
            writer.start_file(entry, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    };

    write_pk3(
        "pak0.pk3",
        &[
            ("maps/oasis.bsp", b"oasis"),
            ("maps/goldrush.bsp", b"goldrush"),
            (
                "scripts/base.shader",
                b"textures/base/wall { { map textures/base/wall.tga } }\n",
            ),
        ],
    );
    write_pk3(
        "map_no_shaders.pk3",
        &[("maps/no_shaders.bsp", b"no_shaders")],
    );
    write_pk3(
        "map_with_shaders.pk3",
        &[
            ("maps/with_shaders.bsp", b"with_shaders"),
            (
                "scripts/custom.shader",
                b"textures/custom/trim { { map textures/custom/trim.tga } }\n",
            ),
        ],
    );

    let base_vfs = Vfs::mount(VfsConfig::new(&root, "", "etmain")).unwrap();

    let mut oasis = base_vfs.rescoped();
    oasis.set_local_map_scope(Some("oasis"));
    let res_oasis = MapVfsResource::new(oasis);

    let mut goldrush = base_vfs.rescoped();
    goldrush.set_local_map_scope(Some("goldrush"));
    let res_goldrush = MapVfsResource::new(goldrush);

    // Same shader-pak set across rescoped stock maps hits the cached Arc<ShaderLibrary>.
    assert!(Arc::ptr_eq(&res_oasis.shaders, &res_goldrush.shaders));
    assert!(res_oasis.shaders.get("textures/base/wall").is_some());
    assert!(res_oasis.shaders.get("textures/custom/trim").is_none());

    // Activating a custom map pak with NO scripts/*.shader still hits the ShaderLibrary cache.
    let mut no_shaders = base_vfs.rescoped();
    no_shaders.set_local_map_scope(Some("no_shaders"));
    let res_no_shaders = MapVfsResource::new(no_shaders);
    assert!(Arc::ptr_eq(&res_oasis.shaders, &res_no_shaders.shaders));

    // Activating a custom map pak WITH scripts/custom.shader misses and parses the new shader.
    let mut with_shaders = base_vfs.rescoped();
    with_shaders.set_local_map_scope(Some("with_shaders"));
    let res_with_shaders = MapVfsResource::new(with_shaders);
    assert!(!Arc::ptr_eq(&res_oasis.shaders, &res_with_shaders.shaders));
    assert!(
        res_with_shaders
            .shaders
            .get("textures/custom/trim")
            .is_some()
    );

    let _ = std::fs::remove_dir_all(&root);
}
