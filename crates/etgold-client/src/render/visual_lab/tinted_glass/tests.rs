use bevy::asset::AssetPlugin;
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspDrawVert, BspFace, BspHeader, BspLeaf,
    BspMap, BspModel, BspNode, BspPlane, BspShader, BspVisData, FaceType, LUMP_COUNT, LightGrid,
    LumpDirEntry,
};
use etgold_physics::CONTENTS_SOLID;
use etgold_shader::ShaderLibrary;

use super::*;
use crate::render::presets::VisualPreset;

fn solid_rgba(rgba: [u8; 4]) -> RgbaImage {
    RgbaImage::from_pixel(16, 16, image::Rgba(rgba))
}

#[test]
fn chroma_detection_accepts_stained_glass_and_excludes_clear_or_opaque() {
    let mut lib = ShaderLibrary::default();
    lib.add_script(
        r#"
        textures/test/stained_glass
        {
            surfaceparm glass
            surfaceparm trans
            {
                map textures/test/stained.tga
                blendFunc blend
            }
        }
        textures/test/opaque_brick
        {
            {
                map textures/test/brick.tga
            }
        }
        "#,
    );
    let glass = lib.get("textures/test/stained_glass").expect("glass");
    let brick = lib.get("textures/test/opaque_brick").expect("brick");

    // Saturated crimson stained glass: accepted.
    let red_img = solid_rgba([220, 40, 35, 160]);
    let (tint, chroma) =
        evaluate_tinted_glass_color(Some(&red_img), glass).expect("crimson stained glass");
    assert!(tint.x > tint.y && tint.x > tint.z);
    assert!(chroma >= TINTED_GLASS_MIN_CHROMA);

    // Neutral / clear / grey glass: excluded.
    let clear_img = solid_rgba([185, 190, 195, 110]);
    assert!(evaluate_tinted_glass_color(Some(&clear_img), glass).is_none());
    let grey_img = solid_rgba([120, 120, 120, 140]);
    assert!(evaluate_tinted_glass_color(Some(&grey_img), glass).is_none());

    // Opaque non-glass brush: excluded even with vivid color.
    assert!(evaluate_tinted_glass_color(Some(&red_img), brick).is_none());
}

/// Synthetic IBSP with a solid floor at `z = 0` (`[-2048..2048, -2048..2048, -32..0]`) and
/// `window_count` vertical stained-glass windows elevated at `z = 64..192` facing `+X`.
fn synthetic_cathedral_bsp(window_count: usize) -> BspMap {
    let planes = vec![
        BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        },
        // Solid floor box: [-2048..2048, -2048..2048, -32..0]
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

    let mut draw_verts = Vec::new();
    let mut draw_indexes = Vec::new();
    let mut faces = Vec::new();
    let mut leaf_faces = Vec::new();
    for i in 0..window_count {
        let y0 = -400.0 + (i as f32) * 48.0;
        let y1 = y0 + 36.0;
        let x = 160.0;
        let first_vert = draw_verts.len() as i32;
        let first_index = draw_indexes.len() as i32;
        for pos in [
            glam::Vec3::new(x, y0, 64.0),
            glam::Vec3::new(x, y1, 64.0),
            glam::Vec3::new(x, y1, 192.0),
            glam::Vec3::new(x, y0, 192.0),
        ] {
            draw_verts.push(BspDrawVert {
                position: pos,
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::X,
                color: [255; 4],
            });
        }
        draw_indexes.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
        leaf_faces.push(faces.len() as i32);
        faces.push(BspFace {
            shader_num: 1,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert,
            num_verts: 4,
            first_index,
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
        });
    }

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
                num_leaf_faces: leaf_faces.len() as i32,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
            BspLeaf {
                cluster: 1,
                area: 0,
                mins: [-2560, -2560, -2560],
                maxs: [0, 2560, 2560],
                first_leaf_face: 0,
                num_leaf_faces: leaf_faces.len() as i32,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
        ],
        leaf_faces,
        leaf_brushes: vec![0],
        models: vec![BspModel {
            mins: glam::Vec3::splat(-2560.0),
            maxs: glam::Vec3::splat(2560.0),
            first_face: 0,
            num_faces: faces.len() as i32,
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
        draw_indexes,
        fogs: Vec::new(),
        faces,
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    }
}

#[test]
fn synthetic_ibsp_projects_tinted_cookies_with_bounds_and_cap() {
    let bsp = synthetic_cathedral_bsp(MAX_TINTED_GLASS_COOKIES + 10);
    let clip = ClipMap::from_bsp(&bsp);
    let mut tints = HashMap::new();
    tints.insert(1usize, (Vec3::new(0.15, 0.35, 0.95), 0.72));
    // Sun shining from (+X, +Z) down through the +X windows onto the z=0 floor.
    let sun_dir_et = glam::Vec3::new(0.6, 0.0, 0.8).normalize();
    let proj = extract_tinted_glass_projections(&bsp, &clip, &tints, sun_dir_et, Vec3::ONE);

    assert_eq!(proj.surface_count, MAX_TINTED_GLASS_COOKIES + 10);
    assert!(!proj.specs.is_empty());
    assert!(proj.specs.len() <= MAX_TINTED_GLASS_COOKIES);
    for spec in &proj.specs {
        assert!(spec.hit_pos_bevy.is_finite());
        assert!(spec.hit_normal_bevy.is_finite());
        assert!(spec.right_bevy.is_finite());
        assert!(spec.up_bevy.is_finite());
        assert!(spec.half_extents.is_finite());
        assert!(spec.tint_linear.is_finite());
        assert!(spec.opacity.is_finite() && (0.06..=0.28).contains(&spec.opacity));
        // Receiving floor is at Bevy y = 0 with upward normal +Y.
        assert!(
            spec.hit_pos_bevy.y.abs() < 1.0,
            "hit_pos={:?}",
            spec.hit_pos_bevy
        );
        assert!(spec.hit_normal_bevy.y > 0.95);
    }
}

#[test]
fn tinted_glass_system_spawns_and_despawns_cleanly_on_toggle_and_bypass() {
    let bsp = synthetic_cathedral_bsp(3);
    let clip = ClipMap::from_bsp(&bsp);
    let mut tints = HashMap::new();
    tints.insert(1usize, (Vec3::new(0.9, 0.2, 0.15), 0.75));
    let sun_dir_et = glam::Vec3::new(0.6, 0.0, 0.8).normalize();
    let proj = extract_tinted_glass_projections(&bsp, &clip, &tints, sun_dir_et, Vec3::ONE);
    assert_eq!(proj.specs.len(), 3);

    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Mesh>()
        .init_asset::<Image>()
        .init_asset::<StandardMaterial>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<VisualLabConfig>()
        .insert_resource(VisualLabRuntimeAssets {
            has_sun: true,
            ..Default::default()
        })
        .insert_resource(proj)
        .add_systems(Update, update_tinted_glass_shadows_system);

    let cookie_count = |app: &mut App| {
        app.world_mut()
            .query_filtered::<(), With<TintedGlassCookieEntity>>()
            .iter(app.world())
            .count()
    };

    // Off by default: zero cookies spawned.
    app.update();
    assert_eq!(cookie_count(&mut app), 0);
    assert_eq!(
        app.world()
            .resource::<VisualLabRuntimeAssets>()
            .tinted_glass_cookies,
        0
    );

    // Enable r_expTintedGlassShadows: merges all 3 cookies into 1 vertex-colored mesh entity
    // sharing 1 StandardMaterial, while preserving the projected cookie count.
    {
        let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
        cfg.enabled = true;
        cfg.tinted_glass_shadows = true;
    }
    app.update();
    assert_eq!(cookie_count(&mut app), 1);
    assert_eq!(app.world().resource::<Assets<StandardMaterial>>().len(), 1);
    assert_eq!(
        app.world()
            .resource::<VisualLabRuntimeAssets>()
            .tinted_glass_cookies,
        3
    );
    {
        let mut q = app
            .world_mut()
            .query_filtered::<&Mesh3d, With<TintedGlassCookieEntity>>();
        let mesh_handle = q.single(app.world()).expect("single merged cookie mesh");
        let mesh = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh_handle.0)
            .expect("merged mesh asset");
        assert_eq!(mesh.count_vertices(), 3 * 4);
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
    }

    // Classic bypass despawns the merged cookie entity cleanly.
    app.world_mut()
        .insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
    app.update();
    assert_eq!(cookie_count(&mut app), 0);
    assert_eq!(
        app.world()
            .resource::<VisualLabRuntimeAssets>()
            .tinted_glass_cookies,
        0
    );

    // Re-enable Enhanced (reuses the cached shared StandardMaterial — still len == 1), then
    // verify r_shadowQuality 0 despawns cookies cleanly.
    app.world_mut()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold));
    app.update();
    assert_eq!(cookie_count(&mut app), 1);
    assert_eq!(app.world().resource::<Assets<StandardMaterial>>().len(), 1);
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .shadow_quality = Some(0);
    app.update();
    assert_eq!(cookie_count(&mut app), 0);
}
