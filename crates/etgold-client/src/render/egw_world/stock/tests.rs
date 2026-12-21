use etgold_bsp::egw::EgwInlineBrushFace;
use etgold_bsp::{EgwCollisionBrush, EgwManifest, EgwSurfaceTable};
use etgold_models::{GlbImage, GlbMaterial, GlbPrimitive, GlbScene, GlbTextureRef};
use etgold_physics::{CONTENTS_SOLID, SURF_NODRAW};
use etgold_shader::ShaderLibrary;

use super::brushes::{brush_planes, face_winding};
use super::*;
use crate::render::bsp_loader::TextureCache;
use crate::render::material::{Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::presets::RenderSettings;

fn encode_png(rgba: &image::RgbaImage) -> Vec<u8> {
    let mut png = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("encode test png");
    png
}

fn solid_png(pixel: [u8; 4]) -> Vec<u8> {
    encode_png(&image::RgbaImage::from_pixel(2, 2, image::Rgba(pixel)))
}

fn tex_ref(image: usize) -> Option<GlbTextureRef> {
    Some(GlbTextureRef {
        image,
        tex_coord: 0,
    })
}

fn unit_quad_prim(material: Option<usize>) -> GlbPrimitive {
    GlbPrimitive {
        node_name: Some("prop_mesh".to_owned()),
        mesh_name: Some("prop_mesh".to_owned()),
        material,
        positions: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(32.0, 0.0, 0.0),
            Vec3::new(32.0, 32.0, 0.0),
            Vec3::new(0.0, 32.0, 0.0),
        ],
        normals: vec![Vec3::Z; 4],
        uvs: vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0, 0.0),
            Vec2::new(1.0, 1.0),
            Vec2::new(0.0, 1.0),
        ],
        colors: None,
        indices: vec![0, 1, 2, 0, 2, 3],
    }
}

#[test]
fn q3_model_and_material_names_are_recognised() {
    assert!(is_q3_model_path(
        "models/mapobjects/miltary_trim/sandbag1_45.md3"
    ));
    assert!(is_q3_model_path("models/furniture/barrel/barrel_a.MDC"));
    assert!(!is_q3_model_path("models/ironvalley/house.glb"));
    assert!(is_q3_material_name("textures/town_wall/town_c38a"));
    assert!(is_q3_material_name(
        "models/mapobjects/tree_temperate_sd/leaves_temperate1"
    ));
    assert!(!is_q3_material_name("house_walls"));
    assert!(!is_q3_material_name("textures/../secret"));
}

#[test]
fn box_face_winding_is_the_clipped_quad() {
    let brush = EgwCollisionBrush {
        mins: [1000.0, -16.0, 0.0],
        maxs: [1064.0, 16.0, 128.0],
        contents: 1,
        planes: Vec::new(),
    };
    let planes = brush_planes(&brush);
    let w = face_winding(
        &planes,
        0,
        Vec3::from_array(brush.mins),
        Vec3::from_array(brush.maxs),
    )
    .expect("+X face");
    assert_eq!(w.len(), 4);
    for p in w {
        assert!((p.x - 1064.0).abs() < 0.01);
        assert!(p.y >= -16.01 && p.y <= 16.01 && p.z >= -0.01 && p.z <= 128.01);
    }
}

#[test]
fn custom_glb_prop_renders_embedded_pbr_textures_and_averages_base_color() {
    let scene = GlbScene {
        primitives: vec![unit_quad_prim(Some(0))],
        materials: vec![GlbMaterial {
            name: Some("Wood_Planks".to_owned()),
            base_color_factor: [1.0, 1.0, 1.0, 1.0],
            base_color_texture: tex_ref(0),
            metallic_factor: 0.25,
            roughness_factor: 0.7,
            metallic_roughness_texture: tex_ref(1),
            normal_texture: tex_ref(2),
            ..GlbMaterial::default()
        }],
        images: vec![
            GlbImage {
                name: Some("albedo".to_owned()),
                mime_type: "image/png".to_owned(),
                bytes: solid_png([64, 128, 32, 255]),
            },
            GlbImage {
                name: Some("orm".to_owned()),
                mime_type: "image/png".to_owned(),
                bytes: solid_png([255, 180, 50, 255]),
            },
            GlbImage {
                name: Some("normal".to_owned()),
                mime_type: "image/png".to_owned(),
                bytes: solid_png([128, 128, 255, 255]),
            },
        ],
        ..GlbScene::default()
    };

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: None,
        settings: &settings,
        material_cache: None,
    };

    let second_lod = scene.clone();
    let model = build_stock_glb_model(&mut ctx, scene, None, &mut Q3TextureAverageCache::default());
    assert_eq!(model.parts.len(), 1);
    let ModelMaterial::Enhanced(mat_h) = &model.parts[0].1 else {
        panic!("expected Q3EnhancedMaterial wrapping embedded PBR StandardMaterial");
    };
    let mat = ctx.q3_materials.get(mat_h).expect("enhanced material");
    assert!(mat.base.base_color_texture.is_some());
    assert!(mat.base.metallic_roughness_texture.is_some());
    assert!(mat.base.normal_map_texture.is_some());
    assert!((mat.base.metallic - 0.25).abs() < 1e-5);
    assert!((mat.base.perceptual_roughness - 0.7).abs() < 1e-5);

    let info = model.info.expect("prop model info");
    let expected = Vec3::new(64.0 / 255.0, 128.0 / 255.0, 32.0 / 255.0);
    assert!(
        (info.average_srgb - expected).length() < 0.01,
        "expected average_srgb near {expected:?}, got {:?}",
        info.average_srgb
    );
    let baked_scene = model.scene.expect("retained scene");
    assert!(baked_scene.images.is_empty());
    let [br, bg, bb, _] = baked_scene.materials[0].base_color_factor;
    assert!((Vec3::new(br, bg, bb) - expected).length() < 0.01);

    // Another LOD can reuse live handles, but the same bytes in a different role must
    // be processed separately. A new map generation starts with an empty index.
    use crate::render::models::{GlbTextureRole, decode_glb_texture};
    let color = mat.base.base_color_texture.clone().unwrap();
    let load = |ctx: &mut Q3ModelAssetCtx<'_>, role| {
        decode_glb_texture(&second_lod, tex_ref(0), role, &mut Default::default(), ctx).unwrap()
    };
    assert_eq!(color, load(&mut ctx, GlbTextureRole::BaseColor));
    assert_ne!(color, load(&mut ctx, GlbTextureRole::Normal));
    ctx.textures.begin_map_generation();
    assert_ne!(color, load(&mut ctx, GlbTextureRole::BaseColor));
}

#[test]
fn q3_named_glb_material_still_routes_through_q3_shader_pipeline() {
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r#"
        textures/custom/glow
        {
            {
                map textures/custom/glow.tga
                blendFunc GL_ONE GL_ONE
            }
        }
        "#,
    );
    let scene = GlbScene {
        primitives: vec![unit_quad_prim(Some(0)), unit_quad_prim(Some(1))],
        materials: vec![
            GlbMaterial {
                name: Some("textures/custom/glow".to_owned()),
                ..GlbMaterial::default()
            },
            GlbMaterial {
                name: Some("Custom_Bark".to_owned()),
                base_color_texture: tex_ref(0),
                ..GlbMaterial::default()
            },
        ],
        images: vec![GlbImage {
            name: Some("bark".to_owned()),
            mime_type: "image/png".to_owned(),
            bytes: solid_png([120, 80, 40, 255]),
        }],
        ..GlbScene::default()
    };

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: Some(&lib),
        settings: &settings,
        material_cache: None,
    };

    let model = build_stock_glb_model(&mut ctx, scene, None, &mut Q3TextureAverageCache::default());
    assert_eq!(model.parts.len(), 2);
    let ModelMaterial::Enhanced(q3_h) = &model.parts[0].1 else {
        panic!("expected Q3 shader material");
    };
    let q3_mat = ctx.q3_materials.get(q3_h).expect("q3 mat");
    assert_eq!(q3_mat.base.alpha_mode, AlphaMode::Add);
    let ModelMaterial::Enhanced(pbr_h) = &model.parts[1].1 else {
        panic!("expected embedded PBR material");
    };
    let pbr_mat = ctx.q3_materials.get(pbr_h).expect("pbr mat");
    assert!(pbr_mat.base.base_color_texture.is_some());
    assert_eq!(pbr_mat.base.alpha_mode, AlphaMode::Opaque);
}

#[test]
fn bake_embedded_base_color_averages_weights_alpha_and_handles_invalid_images() {
    let mut foliage = image::RgbaImage::new(2, 2);
    foliage.put_pixel(0, 0, image::Rgba([51, 153, 51, 255]));
    foliage.put_pixel(1, 0, image::Rgba([51, 153, 51, 255]));
    foliage.put_pixel(0, 1, image::Rgba([0, 0, 0, 0]));
    foliage.put_pixel(1, 1, image::Rgba([0, 0, 0, 0]));

    let mut scene = GlbScene {
        primitives: vec![
            unit_quad_prim(Some(0)),
            unit_quad_prim(Some(1)),
            unit_quad_prim(Some(2)),
        ],
        materials: vec![
            GlbMaterial {
                name: Some("Leaves".to_owned()),
                base_color_factor: [1.0; 4],
                base_color_texture: tex_ref(0),
                ..GlbMaterial::default()
            },
            GlbMaterial {
                name: Some("Corrupt".to_owned()),
                base_color_factor: [0.4, 0.3, 0.2, 1.0],
                base_color_texture: tex_ref(1),
                ..GlbMaterial::default()
            },
            GlbMaterial {
                name: Some("MissingIdx".to_owned()),
                base_color_factor: [0.5, 0.5, 0.5, 1.0],
                base_color_texture: tex_ref(99),
                ..GlbMaterial::default()
            },
        ],
        images: vec![
            GlbImage {
                name: Some("leaves".to_owned()),
                mime_type: "image/png".to_owned(),
                bytes: encode_png(&foliage),
            },
            GlbImage {
                name: Some("corrupt".to_owned()),
                mime_type: "image/png".to_owned(),
                bytes: b"not-a-valid-png".to_vec(),
            },
        ],
        ..GlbScene::default()
    };

    bake_embedded_base_color_averages(&mut scene);

    // Opaque green pixels win over transparent black background pixels.
    let [r, g, b, _] = scene.materials[0].base_color_factor;
    assert!((Vec3::new(r, g, b) - Vec3::new(0.2, 0.6, 0.2)).length() < 0.01);
    assert!(scene.materials[0].base_color_texture.is_none());
    // Corrupt and out-of-bounds image references fall back cleanly without panicking.
    assert_eq!(scene.materials[1].base_color_factor, [0.4, 0.3, 0.2, 1.0]);
    assert_eq!(scene.materials[2].base_color_factor, [0.5, 0.5, 0.5, 1.0]);

    let info = EgwPropModelInfo::from_scene(&scene).expect("prop model info");
    let expected_avg = Vec3::new(1.1 / 3.0, 1.4 / 3.0, 0.9 / 3.0);
    assert!((info.average_srgb - expected_avg).length() < 0.01);
}

#[test]
fn egw_inline_models_build_textured_and_fallback_meshes_and_skip_nodraw_triggers() {
    use etgold_bsp::{
        EGW_FORMAT_VERSION, EGW_SURFACE_FORMAT_VERSION, EgwBrushPlane, EgwInlineModel,
    };

    let box_planes = |lo: [f32; 3], hi: [f32; 3], flags: u32| -> Vec<EgwBrushPlane> {
        vec![
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: hi[0],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -lo[0],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: hi[1],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -lo[1],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: hi[2],
                surface_flags: flags,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -lo[2],
                surface_flags: flags,
            },
        ]
    };

    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "inline_test".to_owned(),
        world_mins: [-512.0; 3],
        world_maxs: [512.0; 3],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: String::new(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: etgold_bsp::EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles: Vec::new(),
        instances: Vec::new(),
        collision_brushes: Vec::new(),
        inline_models: vec![
            // *1: textured door brush.
            EgwInlineModel {
                mins: [0.0, 0.0, 0.0],
                maxs: [64.0, 8.0, 96.0],
                brushes: vec![EgwCollisionBrush {
                    mins: [0.0, 0.0, 0.0],
                    maxs: [64.0, 8.0, 96.0],
                    contents: CONTENTS_SOLID,
                    planes: box_planes([0.0, 0.0, 0.0], [64.0, 8.0, 96.0], 0),
                }],
            },
            // *2: untextured solid brush (fallback concrete mesh).
            EgwInlineModel {
                mins: [0.0, 0.0, 0.0],
                maxs: [32.0, 32.0, 32.0],
                brushes: vec![EgwCollisionBrush {
                    mins: [0.0, 0.0, 0.0],
                    maxs: [32.0, 32.0, 32.0],
                    contents: CONTENTS_SOLID,
                    planes: box_planes([0.0, 0.0, 0.0], [32.0, 32.0, 32.0], 0),
                }],
            },
            // *3: nodraw trigger volume (must emit no renderable parts).
            EgwInlineModel {
                mins: [0.0, 0.0, 0.0],
                maxs: [64.0, 64.0, 64.0],
                brushes: vec![EgwCollisionBrush {
                    mins: [0.0, 0.0, 0.0],
                    maxs: [64.0, 64.0, 64.0],
                    contents: CONTENTS_SOLID,
                    planes: box_planes([0.0, 0.0, 0.0], [64.0, 64.0, 64.0], SURF_NODRAW),
                }],
            },
        ],
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };

    let table = EgwSurfaceTable {
        version: EGW_SURFACE_FORMAT_VERSION,
        faces: Vec::new(),
        inline_faces: vec![EgwInlineBrushFace {
            model: 1,
            brush: 0,
            plane: 2, // +Y face at y = 8
            shader: "textures/doors/door_metal".to_owned(),
            s: [1.0, 0.0, 0.0, 0.0],
            t: [0.0, 0.0, -1.0, 0.0],
        }],
    };

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: None,
        settings: &settings,
        material_cache: None,
    };

    let built = build_egw_inline_models(&mut ctx, None, &manifest, Some(&table));
    assert!(built.contains_key(&1), "textured *1 must build a mesh");
    assert!(
        built.contains_key(&2),
        "untextured solid *2 must build fallback mesh"
    );
    assert!(
        !built.contains_key(&3),
        "SURF_NODRAW trigger *3 must not render"
    );

    let door_part = &built[&1][0];
    let door_mesh = meshes.get(&door_part.mesh).expect("door mesh asset");
    let Some(bevy::mesh::VertexAttributeValues::Float32x3(positions)) =
        door_mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("missing positions");
    };
    assert_eq!(positions.len(), 4);
    // ET +Y face at y = 8 maps to Bevy z = -8, and ET z in [0, 96] maps to Bevy y in [0, 96].
    for p in positions {
        assert!(
            (p[2] - (-8.0)).abs() < 0.01,
            "expected Bevy z=-8, got {p:?}"
        );
        assert!(
            p[1] >= -0.01 && p[1] <= 96.01,
            "expected Bevy y in [0,96], got {p:?}"
        );
    }
}

#[test]
fn egw_stream_bounds_clusters_cells_and_separates_distant_regions() {
    let mut builder = EgwStreamBoundsBuilder::default();
    // Two props inside the same 2048u cell merge into one regional bound.
    builder.add_sphere("textures/town/wall_a", Vec3::new(100.0, 0.0, 100.0), 64.0);
    builder.add_sphere("textures/town/wall_a", Vec3::new(300.0, 0.0, 200.0), 64.0);
    // A distant prop 20,000u away gets its own separate bound.
    builder.add_sphere("textures/town/wall_a", Vec3::new(20_000.0, 0.0, 0.0), 128.0);
    // Non-finite inputs are ignored cleanly.
    builder.add_sphere("textures/town/wall_a", Vec3::new(f32::NAN, 0.0, 0.0), 64.0);

    let bounds = builder.finish();
    let wall_bounds = bounds
        .get("textures/town/wall_a")
        .expect("bounds for wall_a");
    assert_eq!(wall_bounds.len(), 2, "expected 2 clustered cells");
    let far_cam = Vec3::new(-10_000.0, 0.0, 0.0);
    let min_dist = wall_bounds
        .iter()
        .map(|b| (far_cam.distance(b.center) - b.radius).max(0.0))
        .fold(f32::INFINITY, f32::min);
    assert!(
        min_dist > 9_000.0,
        "expected distant camera distance > 9000u, got {min_dist}"
    );
}
