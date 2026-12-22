use super::*;

#[test]
fn image_key_strips_known_extensions_and_case() {
    assert_eq!(image_key("gfx/hud/IC_Health.TGA"), "gfx/hud/ic_health");
    assert_eq!(
        image_key("\\icons\\iconw_MP40_1_select"),
        "icons/iconw_mp40_1_select"
    );
    assert_eq!(
        image_key("ui/assets/portraits/axis_win_flag.jpg"),
        "ui/assets/portraits/axis_win_flag"
    );
    // Unknown extensions / dotted directories are kept.
    assert_eq!(image_key("models/v1.0/skin"), "models/v1.0/skin");
    assert_eq!(image_key("fonts/ariblk_27.dat"), "fonts/ariblk_27.dat");
}

#[test]
fn candidates_try_exact_then_all_extensions() {
    assert_eq!(
        candidate_image_paths("gfx/2d/compass"),
        vec![
            "gfx/2d/compass.tga",
            "gfx/2d/compass.jpg",
            "gfx/2d/compass.jpeg",
            "gfx/2d/compass.png",
            "gfx/2d/compass.webp"
        ]
    );
    let with_ext = candidate_image_paths("ui/assets/clouds.jpg");
    assert_eq!(with_ext[0], "ui/assets/clouds.jpg");
    assert_eq!(with_ext.len(), 5);
    assert!(with_ext.contains(&"ui/assets/clouds.tga".to_owned()));
    assert!(candidate_image_paths("  ").is_empty());
}

#[test]
fn resolve_prefers_tga_but_accepts_jpg_override() {
    let only_jpg = |p: &str| p == "gfx/hud/ic_health.jpg";
    assert_eq!(
        resolve_image_path("gfx/hud/ic_health", only_jpg).as_deref(),
        Some("gfx/hud/ic_health.jpg")
    );
    let both = |p: &str| p.ends_with(".tga") || p.ends_with(".jpg");
    assert_eq!(
        resolve_image_path("gfx/hud/ic_health", both).as_deref(),
        Some("gfx/hud/ic_health.tga")
    );
    assert_eq!(resolve_image_path("gfx/hud/missing", |_| false), None);
}

#[test]
fn hud_icon_path_helpers() {
    assert_eq!(
        class_icon_path(PlayerClass::FieldOps),
        "gfx/limbo/ic_fieldops"
    );
    assert_eq!(team_flag_path(Team::Axis), Some("gfx/limbo/flag_axis"));
    assert_eq!(team_flag_path(Team::Spectator), None);
    assert_eq!(rank_icon_path(0), None);
    assert_eq!(rank_icon_path(1).as_deref(), Some("gfx/hud/ranks/rank2"));
    assert_eq!(rank_icon_path(10).as_deref(), Some("gfx/hud/ranks/rank11"));
    assert_eq!(rank_icon_path(11), None);
    assert_eq!(
        fireteam_icon_path("Charlie").as_deref(),
        Some("gfx/hud/fireteam/fireteam3")
    );
    assert_eq!(fireteam_icon_path("Zulu"), None);
    assert_eq!(crosshair_path(0).as_deref(), Some("gfx/2d/crosshaira"));
    assert_eq!(crosshair_path(13).as_deref(), Some("gfx/2d/crosshaird"));
    assert_eq!(crosshair_path(-1), None);
}

#[test]
fn weapon_names_map_to_stock_icons() {
    assert_eq!(weapon_icon_path("MP 40"), Some("icons/iconw_mp40_1_select"));
    assert_eq!(
        weapon_icon_path("Silenced Luger"),
        Some("icons/iconw_silencedluger_1_select")
    );
    assert_eq!(
        weapon_icon_path("Silenced Colt"),
        Some("icons/iconw_silencedcolt_1_select")
    );
    assert_eq!(
        weapon_icon_path("Akimbo Silenced Colts"),
        Some("icons/iconw_silencedakimbocolts_1_select")
    );
    assert_eq!(
        weapon_icon_path("Akimbo Silenced Lugers"),
        Some("icons/iconw_silencedakimbolugers_1_select")
    );
    assert_eq!(
        weapon_icon_path("Akimbo Colts"),
        Some("icons/iconw_akimbocolts_1_select")
    );
    assert_eq!(
        weapon_icon_path("Akimbo Lugers"),
        Some("icons/iconw_akimbolugers_1_select")
    );
    assert_eq!(
        weapon_icon_path("Ka-Bar Knife"),
        Some("icons/iconw_knife_kbar_1_select")
    );
    assert_eq!(
        weapon_icon_path("Knife"),
        Some("icons/iconw_knife_1_select")
    );
    assert_eq!(
        weapon_icon_path("M7 Rifle Grenade"),
        Some("icons/iconw_m1_garand_gren_1_select")
    );
    assert_eq!(
        weapon_icon_path("M1 Garand Scoped"),
        Some("icons/iconw_m1_garand_1_select")
    );
    assert_eq!(
        weapon_icon_path("K43 Scoped"),
        Some("icons/iconw_mauser_1_select")
    );
    assert_eq!(
        weapon_icon_path("Mobile MG42 (Bipod)"),
        Some("icons/iconw_mg42_1_select")
    );
    assert_eq!(
        weapon_icon_path("Allied Grenade"),
        Some("icons/iconw_pineapple_1_select")
    );
    assert_eq!(
        weapon_icon_path("Axis Grenade"),
        Some("icons/iconw_grenade_1_select")
    );
    assert_eq!(
        weapon_icon_path("Bazooka"),
        Some("icons/iconw_bazooka_1_select")
    );
    assert_eq!(weapon_icon_path("MP 34"), Some("icons/iconw_mp34_1_select"));
    assert_eq!(
        weapon_icon_path("Granatwerfer (Deployed)"),
        Some("icons/iconw_mortar_ax_1_select")
    );
    assert_eq!(weapon_icon_path(""), None);
    assert_eq!(weapon_icon_path("Railgun"), None);
    // Every mapped icon is part of the preload list.
    for name in [
        "Knife",
        "Thompson",
        "Panzerfaust",
        "Bazooka",
        "MP 34",
        "Granatwerfer",
        "Ka-Bar Knife",
        "Akimbo Colts",
        "Akimbo Silenced Lugers",
        "Silenced Colt",
        "Satchel Detonator",
        "Binoculars",
    ] {
        let path = weapon_icon_path(name).unwrap();
        assert!(UI_VFS_IMAGE_PATHS.contains(&path), "{path} not preloaded");
    }
}

#[test]
fn stock_fallbacks_are_preloaded() {
    for path in UI_VFS_IMAGE_PATHS {
        if let Some(stock) = stock_weapon_icon_fallback(path) {
            assert!(UI_VFS_IMAGE_PATHS.contains(&stock), "{stock} not preloaded");
            assert_eq!(stock_weapon_icon_fallback(stock), None);
        }
    }
}

#[test]
fn lookup_is_extension_and_case_insensitive() {
    let mut images = UiVfsImages::default();
    images.insert(
        "gfx/2d/Compass.tga",
        UiVfsImage::shared(Handle::default(), UVec2::new(256, 256)),
    );
    assert!(images.contains("gfx/2d/compass"));
    assert!(images.contains("GFX/2D/COMPASS.TGA"));
    assert!(!images.contains("gfx/2d/compass2"));
    assert!(!images.contains(""));
}

#[test]
fn premultiply_clears_white_transparent_tga_pixels_for_egui() {
    let mut img = RgbaImage::new(2, 1);
    img.put_pixel(0, 0, image::Rgba([255, 255, 255, 0]));
    img.put_pixel(1, 0, image::Rgba([255, 255, 255, 255]));
    let premul = premultiply_srgb_for_egui(&img).expect("needs premultiplication");
    assert_eq!(&premul[0..4], &[0, 0, 0, 0]);
    assert_eq!(&premul[4..8], &[255, 255, 255, 255]);

    let opaque = RgbaImage::from_pixel(2, 2, image::Rgba([200, 100, 50, 255]));
    assert!(premultiply_srgb_for_egui(&opaque).is_none());
}

#[test]
fn menu_asset_helpers_never_select_etlegacy_logo() {
    let mut images = UiVfsImages::default();
    assert_eq!(preferred_huge_logo(&images), "ui/assets/et_logo_huge");
    assert_eq!(preferred_small_logo(&images), "ui/assets/et_logo");
    assert_eq!(preferred_clouds_path(&images), "ui/assets/clouds");

    let dummy = || UiVfsImage::shared(Handle::default(), UVec2::new(128, 128));
    // Even if ET:Legacy PK3s are mounted, ETGold never displays ET:Legacy logos.
    images.insert("ui/assets/etl_logo_huge", dummy());
    images.insert("ui/assets/etl_logo", dummy());
    images.insert("textures/skies_sd/wurzburg_clouds", dummy());
    assert_eq!(preferred_huge_logo(&images), "ui/assets/et_logo_huge");
    assert_eq!(preferred_small_logo(&images), "ui/assets/et_logo");
    assert_eq!(
        preferred_clouds_path(&images),
        "textures/skies_sd/wurzburg_clouds"
    );

    assert_eq!(mod_icon_path("legacy"), "ui/assets/mod_legacy");
    assert_eq!(mod_icon_path("ETMAIN"), "ui/assets/mod_etmain");
    assert_eq!(mod_icon_path("noquarter"), "ui/assets/mod_nq");
    assert_eq!(mod_icon_path("custommod"), "ui/assets/mod_unknown");

    for path in [
        "ui/assets/filter_map",
        "ui/assets/filter_pass",
        "ui/assets/filter_bots",
        "ui/assets/check",
        "ui/assets/mod_legacy",
        "ui/assets/logo_sd",
    ] {
        assert!(UI_VFS_IMAGE_PATHS.contains(&path), "{path} not preloaded");
    }
}

/// The pre-LUT per-pixel implementation, kept as the reference for bit-exactness.
fn reference_premultiply(c: u8, a: u8) -> u8 {
    let s = f32::from(c) / 255.0;
    let linear = if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    };
    let l = linear * (f32::from(a) / 255.0);
    let s = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[test]
fn premultiply_lut_matches_per_pixel_formula_exactly() {
    let mut img = RgbaImage::new(256, 254);
    for a in 1..255_u8 {
        for c in 0..=255_u8 {
            img.put_pixel(
                u32::from(c),
                u32::from(a - 1),
                image::Rgba([c, 255 - c, c, a]),
            );
        }
    }
    let out = premultiply_srgb_for_egui(&img).expect("translucent colour needs premul");
    for (px, src) in out.as_chunks::<4>().0.iter().zip(img.pixels()) {
        let a = src.0[3];
        assert_eq!(px[0], reference_premultiply(src.0[0], a));
        assert_eq!(px[1], reference_premultiply(src.0[1], a));
        assert_eq!(px[2], reference_premultiply(src.0[2], a));
        assert_eq!(px[3], a);
    }
}

#[test]
fn canonical_lookups_skip_normalization_but_still_miss() {
    let mut images = UiVfsImages::default();
    images.insert(
        "icons/iconw_MP40_1_select.tga",
        UiVfsImage::shared(Handle::default(), UVec2::ONE),
    );
    assert!(is_canonical_key("icons/iconw_mp40_1_select"));
    assert!(!is_canonical_key("icons/iconw_MP40_1_select"));
    assert!(!is_canonical_key("gfx/2d/compass.tga"));
    assert!(!is_canonical_key("/gfx/2d/compass"));
    assert!(images.contains("icons/iconw_mp40_1_select"));
    assert!(images.contains(weapon_icon_path("MP 40").unwrap()));
    assert!(!images.contains("icons/iconw_thompson_1_select"));
    images.mark_missing("gfx/2d/Nothing.tga");
    assert!(images.is_known_missing("gfx/2d/nothing"));
    for path in UI_VFS_IMAGE_PATHS {
        assert!(is_canonical_key(path), "{path} is not a canonical key");
    }
}

/// Temporary `base/etmain` VFS with a translucent glow (needs an egui premultiplied copy)
/// and an opaque image.
fn temp_ui_vfs(label: &str) -> (std::path::PathBuf, MapVfsResource, RgbaImage) {
    let root =
        std::env::temp_dir().join(format!("etgold-vfs-assets-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (base, home) = (root.join("base"), root.join("home"));
    std::fs::create_dir_all(base.join("etmain/gfx")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();
    let mut glow = RgbaImage::new(2, 1);
    glow.put_pixel(0, 0, image::Rgba([255, 255, 255, 0]));
    glow.put_pixel(1, 0, image::Rgba([255, 128, 0, 128]));
    glow.save(base.join("etmain/gfx/glow.png")).unwrap();
    RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]))
        .save(base.join("etmain/gfx/solid.png"))
        .unwrap();
    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
    (root, MapVfsResource::new(vfs), glow)
}

#[test]
fn egui_copy_is_created_lazily_on_first_egui_use() {
    let (root, res, glow) = temp_ui_vfs("lazy");
    let mut assets = Assets::<Image>::default();
    let mut ui = UiVfsImages {
        source: Some(res.vfs.active_layer_signature()),
        ..default()
    };

    let solid = ensure_ui_image(&res, "gfx/solid", &mut assets, &mut ui).unwrap();
    assert_eq!(
        solid.handle, solid.egui_handle,
        "opaque art shares one texture"
    );
    assert!(!ui.egui_pending("gfx/solid"));

    let img = ensure_ui_image(&res, "gfx/glow", &mut assets, &mut ui).unwrap();
    assert_ne!(img.handle, img.egui_handle);
    assert!(ui.egui_pending("gfx/glow"));
    assert_eq!(
        assets.len(),
        2,
        "no premultiplied duplicate until egui asks"
    );
    assert!(assets.get(&img.egui_handle).is_none());
    let straight = assets.get(&img.handle).unwrap();
    assert_eq!(straight.asset_usage, RenderAssetUsages::RENDER_WORLD);

    // Not requested by egui yet: nothing is built.
    let built = materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |_| false);
    assert_eq!(built, 0);
    assert!(ui.egui_pending("gfx/glow"));

    let egui_id = img.egui_handle.id();
    let built =
        materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |id| id == egui_id);
    assert_eq!(built, 1);
    assert!(!ui.egui_pending("gfx/glow"));
    let expected = premultiply_srgb_for_egui(&glow).unwrap();
    assert_eq!(
        assets.get(&img.egui_handle).unwrap().data.as_deref(),
        Some(&expected[..])
    );
    // Built once only.
    let again =
        materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |id| id == egui_id);
    assert_eq!(again, 0);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ensure_ui_image_dedupes_cross_module_loads() {
    let (root, res, _) = temp_ui_vfs("dedupe");
    let mut assets = Assets::<Image>::default();
    let mut ui = UiVfsImages {
        source: Some(res.vfs.active_layer_signature()),
        ..default()
    };
    let first = ensure_ui_image(&res, "gfx/solid", &mut assets, &mut ui).unwrap();
    let second = ensure_ui_image(&res, "GFX/Solid.png", &mut assets, &mut ui).unwrap();
    assert_eq!(first.handle, second.handle);
    assert_eq!(assets.len(), 1, "decoded and uploaded once");
    assert!(ensure_ui_image(&res, "gfx/missing", &mut assets, &mut ui).is_none());
    assert!(ui.is_known_missing("gfx/missing"));
    assert!(ensure_ui_image(&res, "gfx/missing", &mut assets, &mut ui).is_none());
    assert_eq!(assets.len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn decode_rgba_enforces_dimension_limits_and_rejects_empty() {
    let make_tga_header = |w: u16, h: u16| -> Vec<u8> {
        let mut hdr = vec![0u8; 18];
        hdr[2] = 2; // uncompressed true-color
        hdr[12..14].copy_from_slice(&w.to_le_bytes());
        hdr[14..16].copy_from_slice(&h.to_le_bytes());
        hdr[16] = 32;
        hdr[17] = 0x28;
        hdr
    };

    assert!(decode_rgba(&make_tga_header(0, 0), "empty.tga").is_none());
    assert!(decode_rgba(&make_tga_header(4097, 1), "wide.tga").is_none());
    assert!(decode_rgba(&make_tga_header(1, 4097), "tall.tga").is_none());

    let mut valid = make_tga_header(1, 1);
    valid.extend_from_slice(&[10, 20, 30, 255]);
    let decoded = decode_rgba(&valid, "ok.tga").expect("1x1 TGA within limits");
    assert_eq!(decoded.dimensions(), (1, 1));
}

#[test]
fn build_ui_image_falls_back_on_invalid_dimensions_or_buffer() {
    let zero = build_ui_image(UVec2::ZERO, Vec::new());
    assert_eq!(zero.texture_descriptor.size.width, 1);
    assert_eq!(zero.texture_descriptor.size.height, 1);
    assert_eq!(zero.data.as_deref().map(<[u8]>::len), Some(4));

    let mismatch = build_ui_image(UVec2::new(4, 4), vec![0u8; 8]);
    assert_eq!(mismatch.texture_descriptor.size.width, 1);
    assert_eq!(mismatch.texture_descriptor.size.height, 1);
    assert_eq!(mismatch.data.as_deref().map(<[u8]>::len), Some(4));
}

#[test]
fn command_map_and_et_clouds_loaders_build_mipmaps_and_expected_formats() {
    let (root, res, _) = temp_ui_vfs("mips");
    let mut assets = Assets::<Image>::default();

    let cmd = load_command_map_image(&res.vfs, "gfx/solid", &mut assets).expect("cmd map");
    // 2x2 upscaled 2x -> 4x4 => 3 mip levels (4, 2, 1).
    assert_eq!(cmd.size, UVec2::new(4, 4));
    let cmd_img = assets.get(&cmd.handle).expect("cmd map asset");
    assert_eq!(
        cmd_img.texture_descriptor.format,
        TextureFormat::Rgba8UnormSrgb
    );
    assert_eq!(cmd_img.texture_descriptor.mip_level_count, 3);
    assert_eq!(cmd_img.asset_usage, RenderAssetUsages::RENDER_WORLD);

    let clouds =
        load_et_clouds_image(&res.vfs, "gfx/solid", true, &mut assets).expect("clouds texture");
    let clouds_img = assets.get(&clouds.handle).expect("clouds asset");
    assert_eq!(
        clouds_img.texture_descriptor.format,
        TextureFormat::Rgba8Unorm
    );
    assert_eq!(clouds_img.texture_descriptor.mip_level_count, 2);
    let ImageSampler::Descriptor(desc) = &clouds_img.sampler else {
        panic!("expected sampler descriptor");
    };
    assert_eq!(desc.address_mode_u, ImageAddressMode::Repeat);

    let mask =
        load_et_clouds_image(&res.vfs, "gfx/solid", false, &mut assets).expect("mask texture");
    let mask_img = assets.get(&mask.handle).expect("mask asset");
    assert_eq!(
        mask_img.texture_descriptor.format,
        TextureFormat::Rgba8Unorm
    );
    let ImageSampler::Descriptor(mask_desc) = &mask_img.sampler else {
        panic!("expected sampler descriptor");
    };
    assert_eq!(mask_desc.address_mode_u, ImageAddressMode::ClampToEdge);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn official_vote_previews_are_available_before_map_download() {
    let (root, res, _) = temp_ui_vfs("vote-previews");
    let mut assets = Assets::<Image>::default();
    let mut ui = UiVfsImages::default();
    for map in ["ironvalley", "norddal", "dublonisland"] {
        let path = format!("maps/{map}.egw");
        let key = ensure_levelshot_loaded(&res.vfs, &path, &mut assets, &mut ui).unwrap();
        assert_eq!(key, format!("levelshots/{map}"));
        let preview = ui.get(&key).unwrap();
        assert!(assets.get(&preview.egui_handle).is_some());
    }
    assert!(ensure_levelshot_loaded(&res.vfs, "unknown", &mut assets, &mut ui).is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn inactive_map_preview_overrides_bundled_art_without_activating_the_map() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let (root, _, glow) = temp_ui_vfs("inactive-preview");
    let base = root.join("base");
    let home = root.join("home");
    let cache = home.join("etmain/dlcache");
    std::fs::create_dir_all(&cache).unwrap();
    let file = std::fs::File::create(cache.join("norddal.pk3")).unwrap();
    let mut pak = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    pak.start_file("maps/norddal.egw", opts).unwrap();
    pak.write_all(b"map").unwrap();
    pak.start_file("levelshots/norddal.png", opts).unwrap();
    pak.write_all(&std::fs::read(base.join("etmain/gfx/glow.png")).unwrap())
        .unwrap();
    pak.finish().unwrap();

    let mut vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
    vfs.set_unpure_server_scope(&[], Some("ironvalley"));
    assert!(vfs.read_bytes("levelshots/norddal.png").is_err());
    assert_eq!(read_levelshot(&vfs, "levelshots/norddal"), Some(glow));
    assert!(vfs.read_bytes("maps/norddal.egw").is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn levelshot_cache_evicts_lru_entries_beyond_cap() {
    let root = std::env::temp_dir().join(format!("etgold-levelshot-lru-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (base, home) = (root.join("base"), root.join("home"));
    std::fs::create_dir_all(base.join("etmain/levelshots")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();

    let total = MAX_CACHED_LEVELSHOTS + 4;
    let sample = RgbaImage::from_pixel(2, 2, image::Rgba([64, 96, 128, 255]));
    for i in 0..total {
        sample
            .save(base.join(format!("etmain/levelshots/map{i}.png")))
            .unwrap();
    }
    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
    let mut assets = Assets::<Image>::default();
    let mut ui = UiVfsImages::default();

    for i in 0..MAX_CACHED_LEVELSHOTS {
        let key = ensure_levelshot_loaded(&vfs, &format!("map{i}"), &mut assets, &mut ui);
        assert_eq!(key.as_deref(), Some(format!("levelshots/map{i}").as_str()));
    }
    assert_eq!(ui.len(), MAX_CACHED_LEVELSHOTS);
    assert_eq!(assets.len(), MAX_CACHED_LEVELSHOTS);

    // Touch `map0` so `map1` becomes the least recently used entry.
    assert_eq!(
        ensure_levelshot_loaded(&vfs, "map0", &mut assets, &mut ui).as_deref(),
        Some("levelshots/map0")
    );

    for i in MAX_CACHED_LEVELSHOTS..total {
        let loaded = ensure_levelshot_loaded(&vfs, &format!("map{i}"), &mut assets, &mut ui);
        assert!(loaded.is_some());
    }
    assert_eq!(ui.len(), MAX_CACHED_LEVELSHOTS);
    assert_eq!(assets.len(), MAX_CACHED_LEVELSHOTS);
    assert!(
        ui.contains("levelshots/map0"),
        "touched entry must stay cached"
    );
    assert!(!ui.contains("levelshots/map1"), "LRU entry must be evicted");
    assert!(
        !ui.is_known_missing("levelshots/map1"),
        "evicted entry must remain reloadable"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn shader_aliased_image_materializes_egui_copy_from_target_path() {
    let root = std::env::temp_dir().join(format!(
        "etgold-vfs-assets-shader-alias-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let (base, home) = (root.join("base"), root.join("home"));
    std::fs::create_dir_all(base.join("etmain/gfx")).unwrap();
    std::fs::create_dir_all(base.join("etmain/scripts")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();

    let mut glow = RgbaImage::new(2, 1);
    glow.put_pixel(0, 0, image::Rgba([255, 255, 255, 0]));
    glow.put_pixel(1, 0, image::Rgba([255, 128, 0, 128]));
    glow.save(base.join("etmain/gfx/glow.png")).unwrap();
    std::fs::write(
        base.join("etmain/scripts/test_ui.shader"),
        "sprites/cm_medic_revive\n{\n\t{\n\t\tmap gfx/glow.png\n\t}\n}\n\
         sprites/cm_medic_revive_alt\n{\n\t{\n\t\tmap gfx/glow.png\n\t}\n}\n",
    )
    .unwrap();

    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
    let res = MapVfsResource::new(vfs);
    let mut assets = Assets::<Image>::default();
    let mut ui = UiVfsImages {
        source: Some(res.vfs.active_layer_signature()),
        ..default()
    };

    let img = ensure_ui_image(&res, "sprites/cm_medic_revive", &mut assets, &mut ui).unwrap();
    assert_ne!(img.handle, img.egui_handle);
    assert!(ui.egui_pending("sprites/cm_medic_revive"));

    let egui_id = img.egui_handle.id();
    let built =
        materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |id| id == egui_id);
    assert_eq!(
        built, 1,
        "must re-decode from gfx/glow, not the shader alias"
    );
    assert!(!ui.egui_pending("sprites/cm_medic_revive"));
    let expected = premultiply_srgb_for_egui(&glow).unwrap();
    assert_eq!(
        assets.get(&img.egui_handle).unwrap().data.as_deref(),
        Some(&expected[..])
    );

    // A second shader alias pointing at the same target reuses the materialized egui handle
    // without re-queueing it.
    let alt = ensure_ui_image(&res, "sprites/cm_medic_revive_alt", &mut assets, &mut ui).unwrap();
    assert_eq!(alt.egui_handle, img.egui_handle);
    assert!(!ui.egui_pending("sprites/cm_medic_revive_alt"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn enhance_crosshair_upscales_bleeds_and_builds_mip_chain() {
    assert!(is_crosshair_image_path("gfx/2d/crosshairb"));
    assert!(is_crosshair_image_path("GFX/2D/CrosshairB_Alt"));
    assert!(!is_crosshair_image_path("gfx/2d/compass"));

    // 64x64 stock-like crosshair: crisp white cross + transparent black background.
    let mut src = RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 0, 0]));
    for i in 24..40 {
        src.put_pixel(32, i, image::Rgba([255, 255, 255, 255]));
        src.put_pixel(i, 32, image::Rgba([255, 255, 255, 255]));
    }
    // Semi-transparent accent dot off to the side must keep its opacity.
    src.put_pixel(10, 10, image::Rgba([255, 255, 255, 128]));

    let enhanced = enhance_crosshair_rgba(src);
    assert_eq!(enhanced.dimensions(), (512, 512));
    // Centre of the cross stays opaque white.
    let center = enhanced.get_pixel(260, 260);
    assert_eq!(center.0, [255, 255, 255, 255]);
    // Semi-transparent dot centre keeps ~128 alpha instead of being thresholded away.
    let dot = enhanced.get_pixel(84, 84);
    assert!((96..=160).contains(&dot[3]), "dot alpha={}", dot[3]);
    // Transparent pixels adjacent to the white stroke carry bled white RGB (no dark halo).
    let near = enhanced.get_pixel(260, 180);
    assert_eq!(near[3], 0);
    assert_eq!([near[0], near[1], near[2]], [255, 255, 255]);

    let image = build_alpha_weighted_mip_image(enhanced);
    assert_eq!(image.texture_descriptor.mip_level_count, 10);
    let data = image.data.as_deref().unwrap();
    assert_eq!(data.len(), mip_chain_total_bytes(512, 512));
}

#[test]
fn filter_blend_reticle_masks_convert_white_center_to_transparent_alpha() {
    let mut mask = RgbaImage::new(3, 1);
    mask.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
    mask.put_pixel(1, 0, image::Rgba([188, 188, 188, 255]));
    mask.put_pixel(2, 0, image::Rgba([255, 255, 255, 255]));
    let converted = convert_filter_mask_to_alpha(mask);
    assert_eq!(converted.get_pixel(0, 0).0, [0, 0, 0, 255]);
    assert_eq!(converted.get_pixel(2, 0).0, [0, 0, 0, 0]);
    let mid = converted.get_pixel(1, 0).0;
    assert_eq!([mid[0], mid[1], mid[2]], [0, 0, 0]);
    assert!(
        (100..=155).contains(&mid[3]),
        "mid-grey sRGB must convert to partial vignette alpha, got {}",
        mid[3]
    );

    let root = std::env::temp_dir().join(format!(
        "etgold-vfs-assets-filter-mask-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let (base, home) = (root.join("base"), root.join("home"));
    std::fs::create_dir_all(base.join("etmain/gfx/misc")).unwrap();
    std::fs::create_dir_all(base.join("etmain/scripts")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();

    let mut scope_tex = RgbaImage::new(2, 1);
    scope_tex.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
    scope_tex.put_pixel(1, 0, image::Rgba([255, 255, 255, 255]));
    scope_tex
        .save(base.join("etmain/gfx/misc/reticlesimple.png"))
        .unwrap();
    scope_tex
        .save(base.join("etmain/gfx/misc/binocsimple.png"))
        .unwrap();
    std::fs::write(
        base.join("etmain/scripts/reticle_test.shader"),
        "gfx/misc/reticlesimple\n{\n\t{\n\t\tmap gfx/misc/reticlesimple.png\n\
         \t\tblendFunc GL_ZERO GL_SRC_COLOR\n\t}\n}\n",
    )
    .unwrap();

    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
    let res = MapVfsResource::new(vfs);
    let mut assets = Assets::<Image>::default();
    let mut ui = UiVfsImages {
        source: Some(res.vfs.active_layer_signature()),
        ..default()
    };

    // Explicit `blendFunc GL_ZERO GL_SRC_COLOR` shader converts white interior to alpha 0.
    let scope = ensure_ui_image(&res, "gfx/misc/reticlesimple", &mut assets, &mut ui).unwrap();
    let scope_px = assets.get(&scope.handle).unwrap().data.as_deref().unwrap();
    assert_eq!(&scope_px[0..4], &[0, 0, 0, 255]);
    assert_eq!(&scope_px[4..8], &[0, 0, 0, 0]);

    // Stock opaque `gfx/misc/binocsimple` without a shader script still converts safely.
    let binoc = ensure_ui_image(&res, "gfx/misc/binocsimple", &mut assets, &mut ui).unwrap();
    let binoc_px = assets.get(&binoc.handle).unwrap().data.as_deref().unwrap();
    assert_eq!(&binoc_px[0..4], &[0, 0, 0, 255]);
    assert_eq!(&binoc_px[4..8], &[0, 0, 0, 0]);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn menu_ui_images_ignore_mods_while_hud_images_allow_mod_overrides() {
    assert!(is_menu_ui_image_path("ui/assets/et_logo_huge"));
    assert!(is_menu_ui_image_path("UI/Assets/ET_Logo.TGA"));
    assert!(is_menu_ui_image_path("textures/skies_sd/wurzburg_clouds"));
    assert!(is_menu_ui_image_path("textures/skies_sd/ydnar_lightning"));
    assert!(is_menu_ui_image_path("gfx/loading/camp_map"));
    assert!(is_menu_ui_image_path("ui/assets/portraits/text_win"));
    assert!(is_menu_ui_image_path("gfx/limbo/medals00"));
    assert!(!is_menu_ui_image_path("ui/assets/hudsprint"));
    assert!(!is_menu_ui_image_path("gfx/hud/ic_health"));
    assert!(!is_menu_ui_image_path("gfx/2d/crosshaira"));
    assert!(!is_menu_ui_image_path("icons/iconw_mp40_1_select"));

    let root = std::env::temp_dir().join(format!(
        "etgold-vfs-assets-mod-isolation-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let (base, home) = (root.join("base"), root.join("home"));
    std::fs::create_dir_all(base.join("etmain/ui/assets")).unwrap();
    std::fs::create_dir_all(base.join("etmain/gfx/hud")).unwrap();
    std::fs::create_dir_all(home.join("jaymod/ui/assets")).unwrap();
    std::fs::create_dir_all(home.join("jaymod/gfx/hud")).unwrap();
    std::fs::create_dir_all(home.join("jaymod/scripts")).unwrap();

    // Stock etmain translucent logo (non-black transparent pixel forces lazy egui copy) + HUD.
    let mut stock_logo = RgbaImage::new(2, 1);
    stock_logo.put_pixel(0, 0, image::Rgba([10, 20, 30, 0]));
    stock_logo.put_pixel(1, 0, image::Rgba([10, 20, 30, 255]));
    stock_logo
        .save(base.join("etmain/ui/assets/et_logo_huge.png"))
        .unwrap();
    RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]))
        .save(base.join("etmain/gfx/hud/ic_health.png"))
        .unwrap();

    // Mod overrides both the menu logo and the HUD health icon, plus adds a mod shader.
    let mut mod_logo = RgbaImage::new(2, 1);
    mod_logo.put_pixel(0, 0, image::Rgba([250, 0, 0, 0]));
    mod_logo.put_pixel(1, 0, image::Rgba([250, 0, 0, 255]));
    mod_logo
        .save(home.join("jaymod/ui/assets/et_logo_huge.png"))
        .unwrap();
    RgbaImage::from_pixel(2, 2, image::Rgba([250, 0, 0, 255]))
        .save(home.join("jaymod/gfx/hud/ic_health.png"))
        .unwrap();
    std::fs::write(
        home.join("jaymod/scripts/mod_ui.shader"),
        "ui/assets/et_logo_huge\n{\n\t{\n\t\tmap ui/assets/et_logo_huge.png\n\
         \t\tblendFunc GL_ZERO GL_SRC_COLOR\n\t}\n}\n",
    )
    .unwrap();

    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "jaymod")).unwrap();
    let res = MapVfsResource::new(vfs);
    let mut assets = Assets::<Image>::default();
    let mut ui = UiVfsImages {
        source: Some(res.vfs.active_layer_signature()),
        ..default()
    };

    // Menu logo comes strictly from stock etmain (both straight handle and lazy egui copy).
    let logo = ensure_ui_image(&res, "ui/assets/et_logo_huge", &mut assets, &mut ui).unwrap();
    let logo_px = assets.get(&logo.handle).unwrap().data.as_deref().unwrap();
    assert_eq!(&logo_px[4..8], &[10, 20, 30, 255]);
    let egui_id = logo.egui_handle.id();
    assert_eq!(
        materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |id| id == egui_id),
        1
    );
    let egui_px = assets
        .get(&logo.egui_handle)
        .unwrap()
        .data
        .as_deref()
        .unwrap();
    assert_eq!(&egui_px[4..8], &[10, 20, 30, 255]);

    // In-game HUD icon picks up the mod override.
    let health = ensure_ui_image(&res, "gfx/hud/ic_health", &mut assets, &mut ui).unwrap();
    let health_px = assets.get(&health.handle).unwrap().data.as_deref().unwrap();
    assert_eq!(&health_px[0..4], &[250, 0, 0, 255]);

    let _ = std::fs::remove_dir_all(&root);
}
