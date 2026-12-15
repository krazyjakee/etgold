use super::*;

#[test]
fn normalize_vfs_path_handles_case_slashes_and_rejects_traversal() {
    assert_eq!(
        normalize_vfs_path("Maps\\Oasis.BSP").unwrap(),
        "maps/oasis.bsp"
    );
    assert_eq!(
        normalize_vfs_path("scripts//common.shader").unwrap(),
        "scripts/common.shader"
    );
    assert_eq!(
        normalize_vfs_path("./textures/Egypt/Wall.TGA").unwrap(),
        "textures/egypt/wall.tga"
    );

    // Strictly reject traversal, leading/trailing slashes, null bytes, drive prefixes, empty.
    for bad in [
        "",
        "/",
        "\\",
        "/etc/passwd",
        "\\etc\\passwd",
        "../secret.txt",
        "maps/../secret.txt",
        "maps/../../etc/passwd",
        "maps/..",
        "maps/oasis.bsp/",
        "maps/oasis.bsp\0.txt",
        "C:/windows/system32/cmd.exe",
        "c:\\boot.ini",
        ".",
    ] {
        assert!(
            matches!(normalize_vfs_path(bad), Err(VfsError::InvalidPath { .. })),
            "expected InvalidPath for {bad:?}"
        );
    }

    // Directory normalization permits "" and trailing slashes, still blocks traversal.
    assert_eq!(normalize_vfs_dir("").unwrap(), "");
    assert_eq!(normalize_vfs_dir(".").unwrap(), "");
    assert_eq!(normalize_vfs_dir("Maps/").unwrap(), "maps");
    assert_eq!(
        normalize_vfs_dir("Textures\\Egypt\\").unwrap(),
        "textures/egypt"
    );
    assert!(normalize_vfs_dir("../maps").is_err());
    assert!(normalize_vfs_dir("/maps").is_err());
    assert!(normalize_vfs_dir("maps\0").is_err());
}

#[test]
fn vfs_exact_wet_precedence_all_eight_tiers() {
    let tmp = TestDir::new("precedence");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    // Tier 8 (lowest): base/etmain/pak0.pk3
    write_synthetic_pk3(
        &base.join("etmain/pak0.pk3"),
        &["scripts/"],
        &[
            (
                "scripts/tier.txt",
                b"base-etmain-pak0",
                CompressionMethod::Deflated,
            ),
            (
                "scripts/only_pak0.txt",
                b"from-pak0",
                CompressionMethod::Stored,
            ),
            ("maps/oasis.bsp", b"bsp-base", CompressionMethod::Deflated),
        ],
    );
    // Tier 8 higher lex: base/etmain/zzz.pk3 overrides base/etmain/pak0.pk3
    write_synthetic_pk3(
        &base.join("etmain/zzz.pk3"),
        &[],
        &[
            (
                "scripts/tier.txt",
                b"base-etmain-zzz",
                CompressionMethod::Deflated,
            ),
            (
                "scripts/etmain_pk3.txt",
                b"base-etmain-zzz",
                CompressionMethod::Deflated,
            ),
        ],
    );
    // Tier 7: home/etmain/pak0.pk3 overrides base/etmain/zzz.pk3
    write_synthetic_pk3(
        &home.join("etmain/pak0.pk3"),
        &[],
        &[
            (
                "scripts/tier.txt",
                b"home-etmain-pak0",
                CompressionMethod::Deflated,
            ),
            (
                "scripts/home_etmain_pk3.txt",
                b"home-etmain-pak0",
                CompressionMethod::Deflated,
            ),
        ],
    );
    // Tier 7 reverse lex: home/etmain/zzz.pk3 overrides home/etmain/pak0.pk3
    write_synthetic_pk3(
        &home.join("etmain/zzz.pk3"),
        &[],
        &[(
            "scripts/home_etmain_pk3.txt",
            b"home-etmain-zzz",
            CompressionMethod::Deflated,
        )],
    );
    // Tier 6: base/etmain unpacked overrides home/etmain/*.pk3
    write_loose(
        &base.join("etmain"),
        "scripts/base_etmain_loose.txt",
        b"base-etmain-loose",
    );
    write_loose(
        &base.join("etmain"),
        "scripts/tier.txt",
        b"base-etmain-loose",
    );

    // Tier 5: home/etmain unpacked overrides base/etmain unpacked
    write_loose(
        &home.join("etmain"),
        "scripts/home_etmain_loose.txt",
        b"home-etmain-loose",
    );
    write_loose(
        &home.join("etmain"),
        "scripts/tier.txt",
        b"home-etmain-loose",
    );

    // Tier 4: base/legacy/*.pk3 overrides home/etmain unpacked
    write_synthetic_pk3(
        &base.join("legacy/pak0.pk3"),
        &[],
        &[
            (
                "scripts/tier.txt",
                b"base-mod-pak0",
                CompressionMethod::Deflated,
            ),
            (
                "scripts/mod_pk3.txt",
                b"base-mod-pak0",
                CompressionMethod::Deflated,
            ),
        ],
    );
    write_synthetic_pk3(
        &base.join("legacy/zzz.pk3"),
        &[],
        &[
            (
                "scripts/tier.txt",
                b"base-mod-zzz",
                CompressionMethod::Deflated,
            ),
            (
                "scripts/mod_pk3.txt",
                b"base-mod-zzz",
                CompressionMethod::Deflated,
            ),
        ],
    );

    // Tier 3: home/legacy/*.pk3 overrides base/legacy/*.pk3
    write_synthetic_pk3(
        &home.join("legacy/aaa.pk3"),
        &[],
        &[
            (
                "scripts/tier.txt",
                b"home-mod-aaa",
                CompressionMethod::Deflated,
            ),
            (
                "scripts/home_mod_pk3.txt",
                b"home-mod-aaa",
                CompressionMethod::Deflated,
            ),
        ],
    );
    write_synthetic_pk3(
        &home.join("legacy/zzz.pk3"),
        &[],
        &[(
            "scripts/home_mod_pk3.txt",
            b"home-mod-zzz",
            CompressionMethod::Deflated,
        )],
    );

    // Tier 2: base/legacy unpacked overrides home/legacy/*.pk3
    write_loose(&base.join("legacy"), "scripts/tier.txt", b"base-mod-loose");
    write_loose(
        &base.join("legacy"),
        "scripts/base_mod_loose.txt",
        b"base-mod-loose",
    );

    // Tier 1 (highest): home/legacy unpacked overrides everything
    write_loose(&home.join("legacy"), "scripts/tier.txt", b"home-mod-loose");
    // Mixed-case on disk to test case-insensitive loose lookup on Linux!
    write_loose(
        &home.join("legacy"),
        "Scripts/MixedCase.CFG",
        b"seta r_mode 4",
    );

    let vfs = Vfs::mount(VfsConfig::new(&base, &home, "legacy")).expect("mount vfs");

    assert_eq!(
        vfs.read_string("scripts/tier.txt").unwrap(),
        "home-mod-loose"
    );
    assert_eq!(
        vfs.read_string("SCRIPTS\\BASE_MOD_LOOSE.TXT").unwrap(),
        "base-mod-loose"
    );
    assert_eq!(
        vfs.read_string("scripts/home_mod_pk3.txt").unwrap(),
        "home-mod-zzz"
    );
    assert_eq!(
        vfs.read_string("scripts/mod_pk3.txt").unwrap(),
        "base-mod-zzz"
    );
    assert_eq!(
        vfs.read_string("scripts/home_etmain_loose.txt").unwrap(),
        "home-etmain-loose"
    );
    assert_eq!(
        vfs.read_string("scripts/base_etmain_loose.txt").unwrap(),
        "base-etmain-loose"
    );
    assert_eq!(
        vfs.read_string("scripts/home_etmain_pk3.txt").unwrap(),
        "home-etmain-zzz"
    );
    assert_eq!(
        vfs.read_string("scripts/etmain_pk3.txt").unwrap(),
        "base-etmain-zzz"
    );
    assert_eq!(
        vfs.read_string("scripts/only_pak0.txt").unwrap(),
        "from-pak0"
    );
    assert_eq!(
        vfs.read_string("scripts/mixedcase.cfg").unwrap(),
        "seta r_mode 4"
    );
    assert!(vfs.exists("MAPS/OASIS.BSP"));
    assert!(!vfs.exists("../outside.txt"));
    assert!(!vfs.exists("maps/missing.bsp"));

    // Verify deduplicated list_files across loose + pk3 layers.
    let txt_files = vfs.list_files("scripts", Some(".txt")).unwrap();
    assert_eq!(
        txt_files,
        vec![
            "scripts/base_etmain_loose.txt",
            "scripts/base_mod_loose.txt",
            "scripts/etmain_pk3.txt",
            "scripts/home_etmain_loose.txt",
            "scripts/home_etmain_pk3.txt",
            "scripts/home_mod_pk3.txt",
            "scripts/mod_pk3.txt",
            "scripts/only_pak0.txt",
            "scripts/tier.txt",
        ]
    );
    // Extension without leading dot works identically.
    assert_eq!(
        vfs.list_files("maps", Some("BSP")).unwrap(),
        vec!["maps/oasis.bsp"]
    );
}

#[test]
fn vfs_hot_mount_pk3_overrides_lower_paks() {
    let tmp = TestDir::new("hotmount");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    write_synthetic_pk3(
        &base.join("etmain/pak0.pk3"),
        &[],
        &[("maps/goldrush.bsp", b"old-bsp", CompressionMethod::Stored)],
    );

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();
    assert_eq!(vfs.read_bytes("maps/goldrush.bsp").unwrap(), b"old-bsp");
    assert!(!vfs.exists("maps/custom.bsp"));

    // Simulate autodownloading zzz_custom.pk3 into home/etmain/ and hot-mounting it.
    let new_pk3 = home.join("etmain/zzz_custom.pk3");
    write_synthetic_pk3(
        &new_pk3,
        &[],
        &[
            (
                "maps/goldrush.bsp",
                b"patched-bsp",
                CompressionMethod::Deflated,
            ),
            (
                "maps/custom.bsp",
                b"brand-new-map",
                CompressionMethod::Deflated,
            ),
        ],
    );
    let info = vfs.mount_pk3(&new_pk3).unwrap();
    assert_eq!(info.name, "zzz_custom");
    assert_eq!(info.game_dir, "etmain");
    assert_eq!(info.entry_count, 2);

    assert_eq!(vfs.read_bytes("maps/goldrush.bsp").unwrap(), b"patched-bsp");
    assert_eq!(vfs.read_bytes("maps/custom.bsp").unwrap(), b"brand-new-map");
}

#[test]
fn managed_etmain_paks_follow_overlay_and_pure_precedence() {
    let tmp = TestDir::new("managed_etmain");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");
    let managed = home.join("managed/z_textures.pk3");
    let texture = "textures/example/wall.tga";
    write_synthetic_pk3(
        &base.join("etmain/pak0.pk3"),
        &[],
        &[(texture, b"stock", CompressionMethod::Stored)],
    );
    write_synthetic_pk3(
        &managed,
        &[],
        &[
            (texture, b"hd", CompressionMethod::Stored),
            ("scripts/cheat.shader", b"cheat", CompressionMethod::Stored),
        ],
    );
    write_synthetic_pk3(
        &base.join("custommod/mod.pk3"),
        &[],
        &[(
            "textures/example/modded.tga",
            b"mod",
            CompressionMethod::Stored,
        )],
    );
    write_synthetic_pk3(
        &managed.with_file_name("z_textures2.pk3"),
        &[],
        &[(
            "textures/example/modded.tga",
            b"hd-mod",
            CompressionMethod::Stored,
        )],
    );
    let config = VfsConfig::new(&base, &home, "custommod");
    let ordinary = Vfs::mount(config.clone()).unwrap();
    assert_eq!(ordinary.read_bytes(texture).unwrap(), b"stock");

    let managed2 = managed.with_file_name("z_textures2.pk3");
    let mut vfs = Vfs::mount_with_home_etmain_paks(config, &[managed.clone(), managed2]).unwrap();
    let paks = vfs.paks();
    let hd = paks.iter().find(|pak| pak.name == "z_textures").unwrap();
    let stock = paks.iter().find(|pak| pak.name == "pak0").unwrap();
    let modpak = paks.iter().find(|pak| pak.name == "mod").unwrap();
    assert_eq!(hd.game_dir, "etmain");
    assert_eq!(vfs.read_bytes(texture).unwrap(), b"hd");
    // Client-managed texture packs only ever supply images.
    assert!(!vfs.exists("scripts/cheat.shader"));

    // `sv_pure 1` keeps the texture pack as an overlay above the stock paks, below server mods,
    // and never reports it to the server.
    vfs.set_pure_server(
        1,
        &[modpak.checksum, stock.checksum],
        &["custommod/mod".to_owned(), "etmain/pak0".to_owned()],
    );
    assert_eq!(vfs.is_pak_path_active(&managed), Some(true));
    assert_eq!(vfs.read_bytes(texture).unwrap(), b"hd");
    assert_eq!(
        vfs.read_bytes("textures/example/modded.tga").unwrap(),
        b"mod"
    );
    assert!(!vfs.exists("scripts/cheat.shader"));
    assert_eq!(vfs.referenced_paks(), vec![modpak.checksum]);
}

#[test]
fn layer_precedence_extension_override_and_pure_pak_status() {
    let tmp = TestDir::new("hd_ext_precedence");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");
    let managed = home.join("managed/z_hdet.pk3");
    write_synthetic_pk3(
        &base.join("etmain/pak0.pk3"),
        &[],
        &[(
            "textures/snow/ground.tga",
            b"stock-tga",
            CompressionMethod::Stored,
        )],
    );
    write_synthetic_pk3(
        &managed,
        &[],
        &[(
            "textures/snow/ground.jpg",
            b"hd-jpg",
            CompressionMethod::Stored,
        )],
    );
    let config = VfsConfig::new(&base, &home, "etmain");
    let mut vfs = Vfs::mount_with_home_etmain_paks(config, std::slice::from_ref(&managed)).unwrap();
    let candidates = ["textures/snow/ground.tga", "textures/snow/ground.jpg"];

    // Unpure: higher-precedence HD pack's .jpg overrides stock pak0's .tga.
    assert_eq!(vfs.is_pak_path_active(&managed), Some(true));
    let (resolved, bytes) = vfs.read_first_by_layer_precedence(&candidates).unwrap();
    assert_eq!(resolved, "textures/snow/ground.jpg");
    assert_eq!(bytes, b"hd-jpg");

    // Pure server allowing only pak0: the HD pack stays active and its .jpg still wins.
    let stock = vfs
        .paks()
        .into_iter()
        .find(|pak| pak.name == "pak0")
        .unwrap();
    vfs.set_pure_server(42, &[stock.checksum], &["etmain/pak0".to_owned()]);
    assert_eq!(vfs.is_pak_path_active(&managed), Some(true));
    let (resolved, bytes) = vfs.read_first_by_layer_precedence(&candidates).unwrap();
    assert_eq!(resolved, "textures/snow/ground.jpg");
    assert_eq!(bytes, b"hd-jpg");
    assert!(vfs.referenced_paks().is_empty());
}

/// ET:Legacy `FS_Startup` adds `fs_basegame` between `etmain` and `fs_game`, in both
/// `fs_homepath` and `fs_basepath`.
#[test]
fn vfs_fs_basegame_layer_sits_between_fs_game_and_etmain() {
    let tmp = TestDir::new("basegame");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");
    let pk3 = |root: &Path, rel: &str, file: &str, data: &[u8]| {
        write_synthetic_pk3(
            &root.join(rel),
            &[],
            &[(file, data, CompressionMethod::Stored)],
        );
    };
    // Every layer provides `a.txt`; lower ones also provide files the upper ones lack.
    pk3(&base, "etmain/pak0.pk3", "a.txt", b"etmain-pak");
    pk3(&base, "etmain/pak1.pk3", "b.txt", b"etmain-pak");
    pk3(&base, "basemod/z_base.pk3", "a.txt", b"basegame-pak");
    pk3(&base, "basemod/y_base.pk3", "b.txt", b"basegame-pak");
    write_loose(&home, "basemod/c.txt", b"basegame-home-loose");
    write_loose(&base, "etmain/c.txt", b"etmain-loose");
    pk3(&base, "legacy/pak.pk3", "a.txt", b"fs_game-pak");

    let mount = |basegame: &str, game: &str| {
        Vfs::mount(VfsConfig::new(&base, &home, game).with_base_game(basegame)).unwrap()
    };
    let vfs = mount("basemod", "legacy");
    assert_eq!(vfs.config().fs_basegame.as_deref(), Some("basemod"));
    assert_eq!(vfs.read_bytes("a.txt").unwrap(), b"fs_game-pak");
    assert_eq!(vfs.read_bytes("b.txt").unwrap(), b"basegame-pak");
    assert_eq!(vfs.read_bytes("c.txt").unwrap(), b"basegame-home-loose");

    // Also with `fs_game etmain`, the basegame overrides etmain.
    let vfs = mount("basemod", "etmain");
    assert_eq!(vfs.read_bytes("a.txt").unwrap(), b"basegame-pak");

    // No basegame, or a basegame naming etmain / fs_game, mounts the usual layers.
    for (basegame, game) in [("", "legacy"), ("etmain", "legacy"), ("legacy", "legacy")] {
        let vfs = mount(basegame, game);
        assert_eq!(vfs.config().fs_basegame, None, "{basegame}/{game}");
        assert_eq!(vfs.read_bytes("b.txt").unwrap(), b"etmain-pak");
        assert_eq!(vfs.read_bytes("c.txt").unwrap(), b"etmain-loose");
    }
    assert!(
        Vfs::mount(VfsConfig::new(&base, &home, "legacy").with_base_game("../x")).is_err(),
        "invalid fs_basegame is rejected like FS_InvalidGameDir"
    );

    // A pak downloaded into `<home>/<fs_basegame>` hot-mounts into the basegame tier.
    let mut vfs = mount("basemod", "legacy");
    let new_pk3 = home.join("basemod/zz_new.pk3");
    pk3(&home, "basemod/zz_new.pk3", "b.txt", b"basegame-home-pak");
    let info = vfs.mount_pk3(&new_pk3).unwrap();
    assert_eq!(info.game_dir, "basemod");
    assert_eq!(vfs.read_bytes("b.txt").unwrap(), b"basegame-home-pak");
    assert_eq!(vfs.read_bytes("a.txt").unwrap(), b"fs_game-pak");
}

/// `list_files_in_search_order` follows W:ET search precedence (highest layer first:
/// loose files, then `.pk3`s in reverse alphabetical order), so `ShaderLibrary`'s
/// first-definition-wins merge lets higher-priority content override stock shaders.
#[test]
fn shader_scripts_are_listed_in_search_path_priority_order() {
    let tmp = TestDir::new("shader_order");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");
    write_synthetic_pk3(
        &base.join("etmain/pak0.pk3"),
        &[],
        &[(
            "scripts/z_stock.shader",
            b"textures/a\n{\n}\n",
            CompressionMethod::Stored,
        )],
    );
    write_synthetic_pk3(
        &base.join("etmain/zzz_mod.pk3"),
        &[],
        &[(
            "scripts/a_override.shader",
            b"textures/a\n{\n}\n",
            CompressionMethod::Stored,
        )],
    );
    write_loose(
        &base,
        "etmain/scripts/x_loose.shader",
        b"textures/b\n{\n}\n",
    );

    let vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).expect("mount vfs");
    let listed = vfs
        .list_files_in_search_order("scripts", Some("shader"))
        .expect("list scripts");
    assert_eq!(
        listed,
        vec![
            "scripts/x_loose.shader".to_owned(),
            "scripts/a_override.shader".to_owned(),
            "scripts/z_stock.shader".to_owned(),
        ],
        "loose first, then zzz_mod.pk3 before pak0.pk3"
    );
}
