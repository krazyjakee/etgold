use super::*;

#[test]
fn dlcache_paks_are_quarantined_by_default_but_indexed_for_checksums() {
    let tmp = TestDir::new("dlcache_quarantine");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    write_synthetic_pk3(
        &base.join("etmain/pak0.pk3"),
        &[],
        &[
            ("maps/radar.bsp", b"RADAR_BSP", CompressionMethod::Stored),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"GREEN_PINE",
                CompressionMethod::Stored,
            ),
            (
                "scripts/temperate_trees.shader",
                b"models/mapobjects/tree_temperate_sd/pine { }\n",
                CompressionMethod::Stored,
            ),
        ],
    );
    let xmas_path = home.join("etmain/dlcache/z_radar_xmas.pk3");
    write_synthetic_pk3(
        &xmas_path,
        &[],
        &[
            (
                "maps/radar_xmas.bsp",
                b"XMAS_BSP",
                CompressionMethod::Stored,
            ),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"SNOWY_PINE",
                CompressionMethod::Stored,
            ),
            (
                "scripts/z_radar_xmas.shader",
                b"models/mapobjects/tree_temperate_sd/pine { snowy }\n",
                CompressionMethod::Stored,
            ),
        ],
    );

    let vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).expect("mount vfs");
    let xmas_sum = pk3_file_checksum(&xmas_path).expect("xmas checksum");

    // Quarantined dlcache pak is indexed (for autodownload deduplication) and discoverable for
    // map pickers, but inactive for normal reads and shader enumeration.
    assert!(vfs.paks().iter().any(|p| p.checksum == xmas_sum));
    assert_eq!(vfs.is_pak_path_active(&xmas_path), Some(false));
    assert_eq!(
        vfs.read_bytes("models/mapobjects/tree_temperate_sd/pine.tga")
            .unwrap(),
        b"GREEN_PINE"
    );
    assert!(!vfs.exists("maps/radar_xmas.bsp"));
    assert_eq!(
        vfs.list_files_in_search_order("scripts", Some("shader"))
            .unwrap(),
        vec!["scripts/temperate_trees.shader".to_owned()]
    );
    assert_eq!(
        vfs.list_discoverable_maps().unwrap(),
        vec![
            "maps/radar.bsp".to_owned(),
            "maps/radar_xmas.bsp".to_owned()
        ]
    );
}

#[test]
fn sv_pure_with_referenced_paks_excludes_unreferenced_custom_map_paks() {
    let tmp = TestDir::new("pure_map_scoping");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    let pak0_path = base.join("etmain/pak0.pk3");
    let xmas_path = home.join("etmain/dlcache/z_radar_xmas.pk3");
    let hud_path = home.join("etmain/dlcache/zzz_server_hud.pk3");

    write_synthetic_pk3(
        &pak0_path,
        &[],
        &[
            ("maps/radar.bsp", b"RADAR_BSP", CompressionMethod::Stored),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"GREEN_PINE",
                CompressionMethod::Stored,
            ),
            (
                "scripts/temperate_trees.shader",
                b"models/mapobjects/tree_temperate_sd/pine { green }\n",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &xmas_path,
        &[],
        &[
            (
                "maps/radar_xmas.bsp",
                b"XMAS_BSP",
                CompressionMethod::Stored,
            ),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"SNOWY_PINE",
                CompressionMethod::Stored,
            ),
            (
                "scripts/a_xmas_override.shader",
                b"models/mapobjects/tree_temperate_sd/pine { snowy }\n",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &hud_path,
        &[],
        &[(
            "gfx/hud/server_logo.tga",
            b"SERVER_LOGO",
            CompressionMethod::Stored,
        )],
    );

    let pak0_sum = pk3_file_checksum(&pak0_path).unwrap();
    let xmas_sum = pk3_file_checksum(&xmas_path).unwrap();
    let hud_sum = pk3_file_checksum(&hud_path).unwrap();
    let sv_paks = vec![hud_sum, xmas_sum, pak0_sum];
    let sv_pak_names = vec![
        "etmain/zzz_server_hud".to_owned(),
        "etmain/z_radar_xmas".to_owned(),
        "etmain/pak0".to_owned(),
    ];

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).expect("mount vfs");

    // Server hosts both `radar` and `radar_xmas`, currently running `radar` (`sv_referencedPaks`
    // only references `pak0`). Non-map server pak `zzz_server_hud` stays active, while unreferenced
    // custom map pak `z_radar_xmas` is excluded so stock trees and shaders remain green.
    vfs.set_pure_server_with_referenced(42, &sv_paks, &sv_pak_names, &[pak0_sum], Some("radar"));
    assert_eq!(vfs.is_pak_path_active(&pak0_path), Some(true));
    assert_eq!(vfs.is_pak_path_active(&hud_path), Some(true));
    assert_eq!(vfs.is_pak_path_active(&xmas_path), Some(false));
    assert_eq!(
        vfs.read_bytes("models/mapobjects/tree_temperate_sd/pine.tga")
            .unwrap(),
        b"GREEN_PINE"
    );
    assert_eq!(
        vfs.read_first_by_layer_precedence(&[
            "models/mapobjects/tree_temperate_sd/pine.tga",
            "models/mapobjects/tree_temperate_sd/pine.jpg",
        ])
        .unwrap()
        .1,
        b"GREEN_PINE"
    );
    assert_eq!(
        vfs.read_bytes("gfx/hud/server_logo.tga").unwrap(),
        b"SERVER_LOGO"
    );
    assert_eq!(
        vfs.list_files_in_search_order("scripts", Some("shader"))
            .unwrap(),
        vec!["scripts/temperate_trees.shader".to_owned()]
    );
    // Call Vote -> Map still sees all maps hosted by the server (`sv_paks`).
    assert_eq!(
        vfs.list_discoverable_maps().unwrap(),
        vec![
            "maps/radar.bsp".to_owned(),
            "maps/radar_xmas.bsp".to_owned()
        ]
    );

    // Server switches to `radar_xmas` -> `sv_referencedPaks` now includes `z_radar_xmas`.
    vfs.set_pure_server_with_referenced(
        99,
        &sv_paks,
        &sv_pak_names,
        &[xmas_sum, pak0_sum],
        Some("radar_xmas"),
    );
    assert_eq!(vfs.is_pak_path_active(&xmas_path), Some(true));
    assert_eq!(
        vfs.read_bytes("models/mapobjects/tree_temperate_sd/pine.tga")
            .unwrap(),
        b"SNOWY_PINE"
    );
    assert_eq!(
        vfs.list_files_in_search_order("scripts", Some("shader"))
            .unwrap(),
        vec![
            "scripts/a_xmas_override.shader".to_owned(),
            "scripts/temperate_trees.shader".to_owned(),
        ]
    );
}

#[test]
fn local_map_scope_isolates_custom_map_paks_and_activates_dlcache_maps() {
    let tmp = TestDir::new("local_map_scope");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    let pak0_path = base.join("etmain/pak0.pk3");
    let manual_winter = home.join("etmain/z_radar_winter.pk3");
    let dlcache_xmas = home.join("etmain/dlcache/z_radar_xmas.pk3");
    let hd_pack = home.join("etmain/zz_hd_pack.pk3");

    write_synthetic_pk3(
        &pak0_path,
        &[],
        &[
            ("maps/radar.bsp", b"RADAR_BSP", CompressionMethod::Stored),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"GREEN_PINE",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &manual_winter,
        &[],
        &[
            (
                "maps/radar_winter.bsp",
                b"WINTER_BSP",
                CompressionMethod::Stored,
            ),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"WINTER_PINE",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &dlcache_xmas,
        &[],
        &[
            (
                "maps/radar_xmas.bsp",
                b"XMAS_BSP",
                CompressionMethod::Stored,
            ),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"XMAS_PINE",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &hd_pack,
        &[],
        &[(
            "textures/common/hd_test.tga",
            b"HD_TEX",
            CompressionMethod::Stored,
        )],
    );

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).expect("mount vfs");
    assert!(vfs.needs_local_map_scope("radar"));

    // Offline `/map radar`: excludes both manual `z_radar_winter.pk3` and dlcache `z_radar_xmas.pk3`,
    // while keeping stock `pak0.pk3` and non-map `zz_hd_pack.pk3`.
    vfs.set_local_map_scope(Some("radar"));
    assert!(!vfs.needs_local_map_scope("radar"));
    assert_eq!(vfs.is_pak_path_active(&pak0_path), Some(true));
    assert_eq!(vfs.is_pak_path_active(&hd_pack), Some(true));
    assert_eq!(vfs.is_pak_path_active(&manual_winter), Some(false));
    assert_eq!(vfs.is_pak_path_active(&dlcache_xmas), Some(false));
    assert_eq!(
        vfs.read_bytes("models/mapobjects/tree_temperate_sd/pine.tga")
            .unwrap(),
        b"GREEN_PINE"
    );
    assert_eq!(
        vfs.read_bytes("textures/common/hd_test.tga").unwrap(),
        b"HD_TEX"
    );

    // Offline `/map radar_xmas`: activates the quarantined `dlcache` map pak and keeps
    // `z_radar_winter.pk3` excluded.
    assert!(vfs.needs_local_map_scope("radar_xmas"));
    vfs.set_local_map_scope(Some("radar_xmas"));
    assert_eq!(vfs.is_pak_path_active(&dlcache_xmas), Some(true));
    assert_eq!(vfs.is_pak_path_active(&manual_winter), Some(false));
    assert_eq!(
        vfs.read_bytes("models/mapobjects/tree_temperate_sd/pine.tga")
            .unwrap(),
        b"XMAS_PINE"
    );

    // Offline `/map radar_winter`: activates manual winter pak and re-quarantines `dlcache`.
    assert!(vfs.needs_local_map_scope("radar_winter"));
    vfs.set_local_map_scope(Some("radar_winter"));
    assert_eq!(vfs.is_pak_path_active(&manual_winter), Some(true));
    assert_eq!(vfs.is_pak_path_active(&dlcache_xmas), Some(false));
    assert_eq!(
        vfs.read_bytes("models/mapobjects/tree_temperate_sd/pine.tga")
            .unwrap(),
        b"WINTER_PINE"
    );
}

#[test]
fn unpure_server_scope_activates_referenced_dlcache_and_excludes_other_maps() {
    let tmp = TestDir::new("unpure_server_scope");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    let pak0_path = base.join("etmain/pak0.pk3");
    let manual_winter = home.join("etmain/z_radar_winter.pk3");
    let dlcache_mod = home.join("etmain/dlcache/z_server_assets.pk3");

    write_synthetic_pk3(
        &pak0_path,
        &[],
        &[
            ("maps/radar.bsp", b"RADAR_BSP", CompressionMethod::Stored),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"GREEN_PINE",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &manual_winter,
        &[],
        &[
            (
                "maps/radar_winter.bsp",
                b"WINTER_BSP",
                CompressionMethod::Stored,
            ),
            (
                "models/mapobjects/tree_temperate_sd/pine.tga",
                b"WINTER_PINE",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &dlcache_mod,
        &[],
        &[(
            "sound/server/hello.wav",
            b"HELLO",
            CompressionMethod::Stored,
        )],
    );

    let pak0_sum = pk3_file_checksum(&pak0_path).unwrap();
    let dlcache_mod_sum = pk3_file_checksum(&dlcache_mod).unwrap();

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).expect("mount vfs");
    vfs.set_unpure_server_scope(&[pak0_sum, dlcache_mod_sum], Some("radar"));

    assert!(vfs.is_server_scoped());
    assert!(!vfs.is_pure());
    assert_eq!(vfs.is_pak_path_active(&manual_winter), Some(false));
    assert_eq!(vfs.is_pak_path_active(&dlcache_mod), Some(true));
    assert_eq!(
        vfs.read_bytes("models/mapobjects/tree_temperate_sd/pine.tga")
            .unwrap(),
        b"GREEN_PINE"
    );
    assert_eq!(vfs.read_bytes("sound/server/hello.wav").unwrap(), b"HELLO");

    // Disconnect clears server scope and re-quarantines `dlcache`.
    vfs.clear_pure_server();
    assert!(!vfs.is_server_scoped());
    assert_eq!(vfs.is_pak_path_active(&dlcache_mod), Some(false));
}

#[test]
fn base_reads_exclude_mods_third_party_etmain_paks_and_never_reference_paks() {
    let tmp = TestDir::new("base_reads_exclude_mods");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    let pak0_path = base.join("etmain/pak0.pk3");
    let etmain_third_party = home.join("etmain/zzz_clan_menu.pk3");
    let mod_pak = home.join("jaymod/jaymod_ui.pk3");
    let basegame_pak = base.join("legacy/pak3_legacy.pk3");
    let managed_hd = tmp.path().join("etgold-hd/z_etgold_hd_v1.pk3");

    write_synthetic_pk3(
        &pak0_path,
        &[],
        &[
            (
                "ui/assets/et_logo_huge.tga",
                b"STOCK_LOGO",
                CompressionMethod::Stored,
            ),
            (
                "gfx/hud/ic_health.tga",
                b"STOCK_HEALTH",
                CompressionMethod::Stored,
            ),
            (
                "textures/skies_sd/wurzburg_clouds.tga",
                b"STOCK_CLOUDS",
                CompressionMethod::Stored,
            ),
            (
                "locale/client/de.po",
                b"STOCK_DE",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &etmain_third_party,
        &[],
        &[
            (
                "ui/assets/et_logo_huge.tga",
                b"CLAN_LOGO",
                CompressionMethod::Stored,
            ),
            (
                "ui/assets/clan_only.tga",
                b"CLAN_ONLY",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &mod_pak,
        &[],
        &[
            (
                "ui/assets/et_logo_huge.jpg",
                b"MOD_LOGO",
                CompressionMethod::Stored,
            ),
            (
                "gfx/hud/ic_health.tga",
                b"MOD_HEALTH",
                CompressionMethod::Stored,
            ),
            (
                "locale/client/xx.po",
                b"MOD_LANG",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &basegame_pak,
        &[],
        &[
            (
                "ui/assets/et_logo_huge.tga",
                b"BASEGAME_LOGO",
                CompressionMethod::Stored,
            ),
            (
                "locale/client/yy.po",
                b"BASEGAME_LANG",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_synthetic_pk3(
        &managed_hd,
        &[],
        &[(
            "textures/skies_sd/wurzburg_clouds.jpg",
            b"HD_CLOUDS",
            CompressionMethod::Stored,
        )],
    );
    // Loose mod file should also be excluded from base reads.
    fs::create_dir_all(home.join("jaymod/ui/assets")).unwrap();
    fs::write(
        home.join("jaymod/ui/assets/et_logo_huge.tga"),
        b"LOOSE_MOD_LOGO",
    )
    .unwrap();

    let cfg = VfsConfig::new(&base, &home, "jaymod").with_base_game("legacy");
    let mut vfs = Vfs::mount_with_home_etmain_paks(cfg, std::slice::from_ref(&managed_hd))
        .expect("mount vfs");

    // Normal reads still allow mods to override in-game HUD assets.
    assert_eq!(
        vfs.read_bytes("gfx/hud/ic_health.tga").unwrap(),
        b"MOD_HEALTH"
    );

    // Base reads ignore mod loose files, mod pk3s, fs_basegame pk3s, and third-party etmain pk3s.
    assert_eq!(
        vfs.read_base_bytes("ui/assets/et_logo_huge.tga").unwrap(),
        b"STOCK_LOGO"
    );
    assert_eq!(
        vfs.read_first_base_by_layer_precedence(&[
            "ui/assets/et_logo_huge.tga",
            "ui/assets/et_logo_huge.jpg",
        ])
        .unwrap(),
        ("ui/assets/et_logo_huge.tga", b"STOCK_LOGO".to_vec())
    );
    assert_eq!(
        vfs.list_base_files("locale/client", Some("po")).unwrap(),
        vec!["locale/client/de.po".to_owned()]
    );

    // Client-managed HD texture packs remain readable in base mode.
    assert_eq!(
        vfs.read_first_base_by_layer_precedence(&[
            "textures/skies_sd/wurzburg_clouds.tga",
            "textures/skies_sd/wurzburg_clouds.jpg",
        ])
        .unwrap(),
        (
            "textures/skies_sd/wurzburg_clouds.jpg",
            b"HD_CLOUDS".to_vec()
        )
    );

    // Under sv_pure 1 with mod paks ordered ahead of pak0, base reads still return stock pak0
    // and never pollute `referenced_paks`.
    let mod_sum = pk3_file_checksum(&mod_pak).unwrap();
    let pak0_sum = pk3_file_checksum(&pak0_path).unwrap();
    vfs.set_pure_server(
        0x1234_5678,
        &[mod_sum, pak0_sum],
        &["jaymod_ui".to_owned(), "pak0".to_owned()],
    );
    assert_eq!(
        vfs.read_bytes("gfx/hud/ic_health.tga").unwrap(),
        b"MOD_HEALTH"
    );
    let refs_before = vfs.referenced_paks();
    assert_eq!(
        vfs.read_base_bytes("ui/assets/et_logo_huge.tga").unwrap(),
        b"STOCK_LOGO"
    );
    assert_eq!(
        vfs.read_first_base_by_layer_precedence(&[
            "textures/skies_sd/wurzburg_clouds.tga",
            "textures/skies_sd/wurzburg_clouds.jpg",
        ])
        .unwrap(),
        (
            "textures/skies_sd/wurzburg_clouds.jpg",
            b"HD_CLOUDS".to_vec()
        )
    );
    assert_eq!(
        vfs.referenced_paks(),
        refs_before,
        "base UI reads must not mutate pure referenced_paks"
    );
}

#[test]
fn unpure_server_scope_prefers_referenced_dlcache_map_over_stale_local_pak() {
    let tmp = TestDir::new("unpure_dlcache_map_shadow");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    let pak0_path = base.join("etmain/pak0.pk3");
    let stale_local = home.join("legacy/ironvalley.pk3");
    let server_dlcache = home.join("legacy/dlcache/ironvalley.12345678.pk3");

    write_synthetic_pk3(
        &pak0_path,
        &[],
        &[("maps/radar.bsp", b"STOCK_RADAR", CompressionMethod::Stored)],
    );
    write_synthetic_pk3(
        &stale_local,
        &[],
        &[(
            "maps/ironvalley.egw",
            b"OLD_WSW_SUN",
            CompressionMethod::Stored,
        )],
    );
    write_synthetic_pk3(
        &server_dlcache,
        &[],
        &[(
            "maps/ironvalley.egw",
            b"NEW_SOUTH_SUN",
            CompressionMethod::Stored,
        )],
    );

    let pak0_sum = pk3_file_checksum(&pak0_path).unwrap();
    let server_sum = pk3_file_checksum(&server_dlcache).unwrap();

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "legacy")).expect("mount vfs");
    vfs.set_unpure_server_scope(&[pak0_sum, server_sum], Some("ironvalley"));

    assert_eq!(vfs.is_pak_path_active(&stale_local), Some(false));
    assert_eq!(vfs.is_pak_path_active(&server_dlcache), Some(true));
    assert_eq!(
        vfs.read_bytes("maps/ironvalley.egw").unwrap(),
        b"NEW_SOUTH_SUN"
    );

    // Offline local map scoping (no server referenced paks) still activates the local pak.
    vfs.clear_pure_server();
    vfs.set_local_map_scope(Some("ironvalley"));
    assert_eq!(vfs.is_pak_path_active(&stale_local), Some(true));
    assert_eq!(vfs.is_pak_path_active(&server_dlcache), Some(false));
    assert_eq!(
        vfs.read_bytes("maps/ironvalley.egw").unwrap(),
        b"OLD_WSW_SUN"
    );
}
