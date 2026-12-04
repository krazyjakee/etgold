use etgold_models::GlbMaterial;

use super::*;

#[test]
fn hemi_octahedral_encode_decode_round_trips_hemisphere() {
    let dirs = [
        Vec3::Y,
        Vec3::X,
        Vec3::NEG_X,
        Vec3::Z,
        Vec3::NEG_Z,
        Vec3::new(1.0, 1.0, 1.0).normalize(),
        Vec3::new(-0.6, 0.5, 0.62).normalize(),
        Vec3::new(0.3, 0.9, -0.31).normalize(),
    ];
    for dir in dirs {
        let uv = hemi_oct_encode(dir);
        assert!(uv.cmpge(Vec2::ZERO).all() && uv.cmple(Vec2::ONE).all());
        let back = hemi_oct_decode(uv.x, uv.y);
        assert!(
            dir.distance(back) < 1e-4,
            "dir={dir} -> uv={uv} -> back={back}"
        );
    }
}

#[test]
fn bake_hemi_octahedral_atlas_rasterizes_silhouette_and_normals() {
    // Simple upright pyramid in id Tech 3 Z-up space.
    let scene = GlbScene {
        primitives: vec![GlbPrimitive {
            node_name: Some("canopy".to_owned()),
            mesh_name: None,
            material: Some(0),
            positions: vec![
                Vec3::new(-40.0, -40.0, 0.0),
                Vec3::new(40.0, -40.0, 0.0),
                Vec3::new(40.0, 40.0, 0.0),
                Vec3::new(-40.0, 40.0, 0.0),
                Vec3::new(0.0, 0.0, 160.0),
            ],
            normals: vec![Vec3::Z; 5],
            uvs: vec![Vec2::ZERO; 5],
            colors: None,
            indices: vec![0, 1, 4, 1, 2, 4, 2, 3, 4, 3, 0, 4, 0, 2, 1, 0, 3, 2],
        }],
        materials: vec![GlbMaterial {
            base_color_factor: [0.2, 0.5, 0.15, 1.0],
            ..GlbMaterial::default()
        }],
        ..GlbScene::default()
    };

    let atlas = bake_hemi_octahedral_atlas(&scene, None, 4, 24).expect("baked atlas");
    assert_eq!(atlas.atlas_dim, 96);
    assert_eq!(atlas.albedo_rgba.len(), 96 * 96 * 4);
    assert_eq!(atlas.normal_rgba.len(), 96 * 96 * 4);
    assert!(atlas.sphere_radius > 80.0);

    let covered = atlas
        .albedo_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] == 255)
        .count();
    assert!(
        covered > 200,
        "expected covered silhouette pixels, got {covered}"
    );
    assert!(
        covered < 96 * 96,
        "expected transparent background around silhouette"
    );
}

#[test]
fn chunk_builder_packs_multiple_impostors_with_conservative_aabb() {
    let mut builder = ImpostorChunkBuilder::default();
    builder.push(Vec3::new(100.0, 50.0, -200.0), 80.0, 0.5, [1.0; 4]);
    builder.push(Vec3::new(500.0, 70.0, -600.0), 120.0, 1.2, [1.0; 4]);
    assert_eq!(builder.len(), 2);
    let (mesh, aabb) = builder.build().expect("chunk mesh");
    assert_eq!(mesh.count_vertices(), 8);
    assert!(aabb.min().x <= 20.0 && aabb.max().x >= 620.0);
    assert!(aabb.min().y <= -50.0 && aabb.max().y >= 190.0);
}

#[test]
fn impostor_shader_declares_extension_bindings_and_entry_points() {
    for binding in 100..=103 {
        assert!(
            EGW_IMPOSTOR_SHADER_SOURCE.contains(&format!("@binding({binding})")),
            "missing @binding({binding})"
        );
    }
    assert!(EGW_IMPOSTOR_SHADER_SOURCE.contains("fn vertex("));
    assert!(EGW_IMPOSTOR_SHADER_SOURCE.contains("fn fragment("));
    assert!(EGW_IMPOSTOR_SHADER_SOURCE.contains("hemi_oct_encode"));
}

#[test]
fn bake_hemi_octahedral_atlas_honors_q3_shader_alpha_cutout_and_skips_missing() {
    // Build a 16x16 foliage texture: green opaque circle in center, transparent corners.
    let mut leaf_img = image::RgbaImage::new(16, 16);
    for y in 0..16 {
        for x in 0..16 {
            let dx = x as f32 - 7.5;
            let dy = y as f32 - 7.5;
            let px = if dx * dx + dy * dy <= 16.0 {
                image::Rgba([45, 165, 50, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            };
            leaf_img.put_pixel(x, y, px);
        }
    }
    let mut png_bytes = Vec::new();
    leaf_img
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .expect("encode leaf png");

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!(
        "etgold_impostor_alpha_{}_{}",
        std::process::id(),
        nanos
    ));
    let tex_dir = root.join("etmain/models/mapobjects/tree_temperate_sd");
    std::fs::create_dir_all(&tex_dir).expect("create tex dir");
    std::fs::write(tex_dir.join("leaves_temperate1.png"), &png_bytes).expect("write png");
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
        .expect("mount vfs");

    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        models/mapobjects/tree_temperate_sd/leaves_temperate1
        {
            surfaceparm alphashadow
            cull none
            {
                map models/mapobjects/tree_temperate_sd/leaves_temperate1.png
                alphaFunc GE128
            }
        }
        "#,
    );

    // Single upright leaf card quad in id Tech 3 Z-up space with dark/zero base_color_factor.
    let scene = GlbScene {
        primitives: vec![GlbPrimitive {
            node_name: Some("leaf_card".to_owned()),
            mesh_name: None,
            material: Some(0),
            positions: vec![
                Vec3::new(-64.0, 0.0, 0.0),
                Vec3::new(64.0, 0.0, 0.0),
                Vec3::new(64.0, 0.0, 128.0),
                Vec3::new(-64.0, 0.0, 128.0),
            ],
            normals: vec![Vec3::Y; 4],
            uvs: vec![
                Vec2::new(0.0, 1.0),
                Vec2::new(1.0, 1.0),
                Vec2::new(1.0, 0.0),
                Vec2::new(0.0, 0.0),
            ],
            colors: None,
            indices: vec![0, 1, 2, 0, 2, 3],
        }],
        materials: vec![GlbMaterial {
            name: Some("models/mapobjects/tree_temperate_sd/leaves_temperate1".to_owned()),
            base_color_factor: [0.0, 0.0, 0.0, 1.0],
            ..GlbMaterial::default()
        }],
        ..GlbScene::default()
    };

    // Without VFS/texture, alpha-tested stock foliage skips baking rather than emitting black
    // opaque squares (#139 comment #2).
    assert!(bake_hemi_octahedral_atlas(&scene, None, 2, 16).is_none());

    // With VFS + shader library, leaf card bakes green silhouette with transparent corners.
    let atlas = bake_hemi_octahedral_atlas_from_vfs(&scene, None, 3, 24, Some((&vfs, &shaders)))
        .expect("alpha-cutout foliage atlas");
    let opaque_pixels: Vec<&[u8; 4]> = atlas
        .albedo_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] == 255)
        .collect();
    assert!(
        !opaque_pixels.is_empty(),
        "leaf silhouette must be rasterized"
    );
    let transparent_pixels = atlas
        .albedo_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] == 0)
        .count();
    let opaque_count = opaque_pixels.len();
    assert!(
        transparent_pixels > opaque_count,
        "transparent leaf corners must stay cut out ({transparent_pixels} vs {opaque_count})",
    );
    for px in opaque_pixels {
        assert!(
            px[1] > px[0] && px[1] > px[2],
            "baked leaf pixels should be green, not black squares: {px:?}"
        );
    }

    // Embedded glTF AlphaMode::Mask texture also cuts out transparent corners automatically.
    let embedded_scene = GlbScene {
        primitives: scene.primitives,
        materials: vec![GlbMaterial {
            name: Some("PbrLeaves".to_owned()),
            base_color_factor: [1.0, 1.0, 1.0, 1.0],
            base_color_texture: Some(etgold_models::GlbTextureRef {
                image: 0,
                tex_coord: 0,
            }),
            alpha_mode: GlbAlphaMode::Mask,
            alpha_cutoff: 0.5,
            ..GlbMaterial::default()
        }],
        images: vec![etgold_models::GlbImage {
            name: Some("leaf".to_owned()),
            mime_type: "image/png".to_owned(),
            bytes: png_bytes,
        }],
        ..GlbScene::default()
    };
    let embedded_atlas =
        bake_hemi_octahedral_atlas(&embedded_scene, None, 3, 24).expect("embedded mask atlas");
    let emb_opaque = embedded_atlas
        .albedo_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] == 255)
        .count();
    let emb_trans = embedded_atlas
        .albedo_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[3] == 0)
        .count();
    assert!(emb_opaque > 0 && emb_trans > emb_opaque);

    let _ = std::fs::remove_dir_all(&root);
}
