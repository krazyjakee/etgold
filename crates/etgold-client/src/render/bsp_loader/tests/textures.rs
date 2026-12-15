use super::*;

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
        mat.extension.params.exp_info.z & crate::render::material::Q3_META_ALLOW_POM,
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
