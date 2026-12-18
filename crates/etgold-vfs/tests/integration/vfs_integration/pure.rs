use super::*;

#[test]
fn com_block_checksum_and_keyed_match_md4_xor_vectors() {
    // RFC 1320 MD4("") = 31d6cfe0 d16ae931 b73c59d7 e0c089c0
    // LE u32 XOR = 0xe0cfd631 ^ 0x31e96ad1 ^ 0xd7593cb7 ^ 0xc089c0e0 = 0xc6f640b7
    assert_eq!(com_block_checksum(b""), 0xc6f6_40b7);

    // RFC 1320 MD4("abc") = a448017a af21d852 5fc10ae8 7aa6729d
    // LE u32 XOR = 0x7a0148a4 ^ 0x52d821af ^ 0xe80ac15f ^ 0x9d72a67a = 0x5da10e2e
    assert_eq!(com_block_checksum(b"abc"), 0x5da1_0e2e);

    // Keyed version must equal unkeyed checksum over [key.to_le_bytes(), data].
    let payload = b"Wolfenstein: Enemy Territory";
    let key = 0x1234_5678u32;
    let mut combined = Vec::from(key.to_le_bytes());
    combined.extend_from_slice(payload);
    assert_eq!(
        com_block_checksum_key(payload, key),
        com_block_checksum(&combined)
    );
    assert_ne!(
        com_block_checksum_key(payload, key),
        com_block_checksum_key(payload, key ^ 1)
    );
}

#[test]
fn pk3_checksum_matches_fs_load_zip_file_algorithm() {
    let tmp = TestDir::new("pak_checksum");
    let pk3_path = tmp.path().join("etmain/test_pak.pk3");
    let a = b"alpha shader data";
    let b = b"beta map geometry";
    write_synthetic_pk3(
        &pk3_path,
        &["scripts/", "maps/"],
        &[
            ("scripts/a.shader", a, CompressionMethod::Deflated),
            ("maps/b.bsp", b, CompressionMethod::Stored),
        ],
    );

    let expected_crcs = [crc32_bytes(a), crc32_bytes(b)];
    let expected_table = encode_crc32_table(&expected_crcs);
    let expected_checksum = com_block_checksum(&expected_table) as i32;
    let feed = 0xDEAD_BEEFu32;
    let expected_pure = com_block_checksum_key(&expected_table, feed) as i32;

    let mut vfs = Vfs::mount(VfsConfig::new(tmp.path(), tmp.path(), "etmain")).unwrap();
    let paks = vfs.paks();
    assert_eq!(paks.len(), 1);
    assert_eq!(paks[0].name, "test_pak");
    assert_eq!(paks[0].entry_count, 2);
    assert_eq!(paks[0].checksum, expected_checksum);

    vfs.set_pure_server(feed, &[expected_checksum], &["test_pak".to_owned()]);
    let paks_after = vfs.paks();
    assert_eq!(paks_after[0].pure_checksum, expected_pure);
}

#[test]
fn sv_pure_enforces_pak_allowlist_and_tracks_referenced_paks() {
    let tmp = TestDir::new("sv_pure");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    write_synthetic_pk3(
        &base.join("etmain/pak0.pk3"),
        &[],
        &[
            (
                "scripts/common.shader",
                b"pure-pak0-shader",
                CompressionMethod::Deflated,
            ),
            ("maps/oasis.bsp", b"pure-oasis", CompressionMethod::Deflated),
        ],
    );
    write_synthetic_pk3(
        &base.join("etmain/pak1.pk3"),
        &[],
        &[
            (
                "scripts/common.shader",
                b"pure-pak1-shader",
                CompressionMethod::Deflated,
            ),
            (
                "textures/pak1/wall.tga",
                b"pure-pak1-texture",
                CompressionMethod::Deflated,
            ),
        ],
    );
    // Unauthorized local pak and loose override
    write_synthetic_pk3(
        &home.join("etmain/zzz_wallhack.pk3"),
        &[],
        &[
            (
                "scripts/common.shader",
                b"cheat-shader",
                CompressionMethod::Stored,
            ),
            (
                "scripts/cheat_only.shader",
                b"only-in-cheat",
                CompressionMethod::Stored,
            ),
        ],
    );
    write_loose(
        &home.join("etmain"),
        "scripts/common.shader",
        b"loose-override",
    );
    write_loose(
        &home.join("etmain"),
        "scripts/loose_only.shader",
        b"loose-only",
    );

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();

    // With sv_pure 0, loose file wins.
    assert_eq!(
        vfs.read_string("scripts/common.shader").unwrap(),
        "loose-override"
    );

    let pak0 = vfs.paks().into_iter().find(|p| p.name == "pak0").unwrap();
    let pak1 = vfs.paks().into_iter().find(|p| p.name == "pak1").unwrap();

    // Activate sv_pure 1 with server order [pak1, pak0] and a missing third pak.
    let feed = 0x55AA_1337u32;
    let missing_checksum = 999_999i32;
    vfs.set_pure_server(
        feed,
        &[pak1.checksum, pak0.checksum, missing_checksum],
        &[
            "pak1".to_owned(),
            "pak0".to_owned(),
            "etmain/missing_map".to_owned(),
        ],
    );
    assert!(vfs.is_pure());

    // Loose override and unauthorized zzz_wallhack.pk3 are bypassed; pak1 wins per sv_paks order.
    assert_eq!(
        vfs.read_string("scripts/common.shader").unwrap(),
        "pure-pak1-shader"
    );
    // Shader scripts are loaded from every pak and do not count as a reference.
    assert!(vfs.referenced_paks().is_empty());
    assert_eq!(
        vfs.read_string("textures/pak1/wall.tga").unwrap(),
        "pure-pak1-texture"
    );
    assert_eq!(vfs.read_string("maps/oasis.bsp").unwrap(), "pure-oasis");

    // Files only in loose dir or unauthorized pk3 return PureViolation and exists() == false.
    assert!(!vfs.exists("scripts/loose_only.shader"));
    assert!(!vfs.exists("scripts/cheat_only.shader"));
    assert!(matches!(
        vfs.read_bytes("scripts/loose_only.shader"),
        Err(VfsError::PureViolation(_))
    ));
    assert!(matches!(
        vfs.read_bytes("scripts/cheat_only.shader"),
        Err(VfsError::PureViolation(_))
    ));
    assert!(matches!(
        vfs.read_bytes("scripts/truly_missing.shader"),
        Err(VfsError::NotFound(_))
    ));

    // list_files respects sv_pure 1 (excludes loose_only and cheat_only).
    assert_eq!(
        vfs.list_files("scripts", Some(".shader")).unwrap(),
        vec!["scripts/common.shader"]
    );

    // Reading pak1 again must not duplicate it in referenced_paks.
    let _ = vfs.read_string("scripts/common.shader").unwrap();
    assert_eq!(vfs.referenced_paks(), vec![pak1.checksum, pak0.checksum]);

    let updated_pak1 = vfs.paks().into_iter().find(|p| p.name == "pak1").unwrap();
    let updated_pak0 = vfs.paks().into_iter().find(|p| p.name == "pak0").unwrap();
    let expected_pure_str = format!(
        "{} {}",
        updated_pak1.pure_checksum, updated_pak0.pure_checksum
    );
    assert_eq!(vfs.referenced_pak_pure_checksums(), expected_pure_str);
    let expected_digest =
        (feed as i32) ^ updated_pak1.pure_checksum ^ updated_pak0.pure_checksum ^ 2;
    assert_eq!(
        vfs.build_cp_command(12345),
        format!("cp 12345 @ {expected_pure_str} {expected_digest}")
    );
}

#[test]
fn script_config_and_levelshot_reads_do_not_reference_paks() {
    let tmp = TestDir::new("pure_refs");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");

    // Shader / text / config / arena / menu / levelshot-only paks, as servers list by the dozen.
    let script_only: [(&str, &str); 6] = [
        ("pak_shaders", "scripts/custom.shader"),
        ("pak_text", "maps/oasis_tc.txt"),
        ("pak_config", "ui/hud.cfg"),
        ("pak_arena", "scripts/oasis.arena"),
        ("pak_menu", "ui/ingame.menu"),
        ("pak_levelshot", "levelshots/oasis.tga"),
    ];
    for (name, file) in script_only {
        write_synthetic_pk3(
            &base.join(format!("etmain/{name}.pk3")),
            &[],
            &[(file, name.as_bytes(), CompressionMethod::Deflated)],
        );
    }
    write_synthetic_pk3(
        &base.join("etmain/pak_map.pk3"),
        &[],
        &[
            ("maps/oasis.bsp", b"bsp", CompressionMethod::Deflated),
            (
                "scripts/oasis.shader",
                b"shader",
                CompressionMethod::Deflated,
            ),
        ],
    );
    write_synthetic_pk3(
        &base.join("etmain/pak_models.pk3"),
        &[],
        &[
            (
                "models/mapobjects/tree.md3",
                b"md3",
                CompressionMethod::Deflated,
            ),
            (
                "levelshots/oasis_cc.tga",
                b"cc",
                CompressionMethod::Deflated,
            ),
        ],
    );

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();
    let paks = vfs.paks();
    let checksums: Vec<i32> = paks.iter().map(|p| p.checksum).collect();
    let names: Vec<String> = paks.iter().map(|p| p.name.clone()).collect();
    let feed = 0x0BAD_F00Du32;
    vfs.set_pure_server(feed, &checksums, &names);

    // The shader-library scan after a pure mount reads every script from every pak.
    for (name, file) in script_only {
        assert_eq!(vfs.read_bytes(file).unwrap(), name.as_bytes());
    }
    let _ = vfs.read_bytes("scripts/oasis.shader").unwrap();
    let _ = vfs.read_bytes("levelshots/oasis_cc.tga").unwrap();
    assert!(vfs.referenced_paks().is_empty());
    let empty_digest = feed as i32;
    assert_eq!(vfs.build_cp_command(7), format!("cp 7 @ {empty_digest}"));

    // Real asset reads reference only the paks they come from.
    let _ = vfs.read_bytes("maps/oasis.bsp").unwrap();
    let _ = vfs.read_bytes("models/mapobjects/tree.md3").unwrap();
    let pak = |name: &str| {
        vfs.paks()
            .into_iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("{name} mounted"))
    };
    let map = pak("pak_map");
    let models = pak("pak_models");
    assert_eq!(vfs.referenced_paks(), vec![map.checksum, models.checksum]);
    let digest = (feed as i32) ^ map.pure_checksum ^ models.pure_checksum ^ 2;
    assert_eq!(
        vfs.build_cp_command(7),
        format!(
            "cp 7 @ {} {} {digest}",
            map.pure_checksum, models.pure_checksum
        )
    );
}

/// `SV_VerifyPaks_f` on the tokens after `@`: every one but the last is a pak checksum, the
/// last must equal `checksum_feed ^ xor(checksums) ^ count`.
fn sv_verify_paks_digest_ok(cp: &str, checksum_feed: i32) -> (bool, usize) {
    let after = cp.split_once(" @ ").expect("cp has an '@' delimiter").1;
    let tokens: Vec<i32> = after
        .split(' ')
        .map(|t| t.parse().expect("cp token is a whole integer"))
        .collect();
    let (&digest, sums) = tokens.split_last().expect("cp has a digest");
    let expected = sums.iter().fold(checksum_feed, |acc, &s| acc ^ s) ^ sums.len() as i32;
    (digest == expected, sums.len())
}

#[test]
fn cp_command_on_pak_heavy_server_fits_and_keeps_a_valid_digest() {
    let feed = 0x1234_5678;
    for (cgame, ui) in [(None, None), (Some(-2_000_000_001), Some(-2_000_000_002))] {
        let mut pure = PureState::new();
        pure.set_pure_server(feed as u32, &[1], &["pak0".into()]);
        for i in 0..150 {
            pure.record_referenced_pak(i, -1_000_000_000 - i);
        }
        let cp = pure.build_cp_command_with_modules(123_456, cgame, ui);
        assert!(cp.len() <= etgold_vfs::MAX_CP_COMMAND_LEN, "{}", cp.len());
        let prefix = match (cgame, ui) {
            (Some(c), Some(u)) => format!("cp 123456 {c} {u} @ -1000000000 "),
            _ => "cp 123456 @ -1000000000 ".to_owned(),
        };
        assert!(cp.starts_with(&prefix), "{cp}");
        let (ok, emitted) = sv_verify_paks_digest_ok(&cp, feed);
        assert!(ok, "digest must cover exactly the emitted checksums: {cp}");
        assert!(emitted > 50 && emitted < 150, "emitted {emitted}");
        // No room was wasted: one more checksum would not have fit.
        assert!(cp.len() + " -1000000000".len() > etgold_vfs::MAX_CP_COMMAND_LEN);
    }

    // A short list is emitted in full.
    let mut pure = PureState::new();
    pure.set_pure_server(feed as u32, &[1], &["pak0".into()]);
    for i in 0..10 {
        pure.record_referenced_pak(i, 7_000 + i);
    }
    let (ok, emitted) = sv_verify_paks_digest_ok(&pure.build_cp_command(5), feed);
    assert!(ok);
    assert_eq!(emitted, 10);
}

#[test]
fn pure_state_standalone_api() {
    let mut pure = PureState::new();
    assert!(!pure.is_pure());
    assert_eq!(pure.build_cp_command(7), "cp 7 @ 0");

    pure.set_pure_server(42, &[100, -200], &["pak0".into(), "pak1".into()]);
    assert!(pure.is_pure());

    pure.record_referenced_pak(100, -1111);
    pure.record_referenced_pak(100, -1111); // duplicate ignored
    pure.record_referenced_pak(-200, 2222);

    assert_eq!(pure.referenced_paks(), &[100, -200]);
    assert_eq!(pure.referenced_pak_pure_checksums(), "-1111 2222");
    let expected_digest = 42i32 ^ (-1111i32) ^ 2222i32 ^ 2i32;
    assert_eq!(
        pure.build_cp_command(99),
        format!("cp 99 @ -1111 2222 {expected_digest}")
    );

    pure.clear_pure_server();
    assert!(!pure.is_pure());
    assert!(pure.referenced_paks().is_empty());
}

#[test]
fn pure_server_still_reads_loose_cfg_files_from_every_search_dir() {
    let tmp = TestDir::new("pure_cfg");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");
    write_synthetic_pk3(
        &base.join("legacy/legacy_v2.83.pk3"),
        &[],
        &[
            ("ui/menus.txt", b"m", CompressionMethod::Stored),
            ("pakonly.cfg", b"from-pak", CompressionMethod::Stored),
        ],
    );
    write_synthetic_pk3(
        &base.join("etmain/pak0.pk3"),
        &[],
        &[("maps/oasis.bsp", b"bsp", CompressionMethod::Stored)],
    );
    write_loose(&home.join("legacy"), "mod_home.cfg", b"legacy-home");
    write_loose(&home.join("etmain"), "home.cfg", b"etmain-home");
    write_loose(&home.join("etmain"), "shadow.cfg", b"etmain-home-shadow");
    write_loose(&base.join("legacy"), "mod_base.cfg", b"legacy-base");
    write_loose(&base.join("etmain"), "base.cfg", b"etmain-base");
    write_loose(&base.join("etmain"), "shadow.cfg", b"etmain-base-shadow");
    write_loose(&base.join("etmain"), "pakonly.cfg", b"loose");
    write_loose(&home.join("etmain"), "scripts/loose.shader", b"x");

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "legacy")).unwrap();
    let paks = vfs.paks();
    let sums: Vec<i32> = paks.iter().map(|p| p.checksum).collect();
    let names: Vec<String> = paks.iter().map(|p| p.name.clone()).collect();
    vfs.set_pure_server(77, &sums, &names);
    assert!(vfs.is_pure());

    for (file, want) in [
        ("mod_home.cfg", "legacy-home"),
        ("home.cfg", "etmain-home"),
        ("mod_base.cfg", "legacy-base"),
        ("base.cfg", "etmain-base"),
        ("shadow.cfg", "etmain-home-shadow"),
        ("pakonly.cfg", "from-pak"),
    ] {
        assert!(vfs.exists(file), "{file}");
        assert_eq!(vfs.read_string(file).unwrap(), want, "{file}");
    }
    // Other loose files stay blocked, and configs never count as pak references.
    assert!(matches!(
        vfs.read_bytes("scripts/loose.shader"),
        Err(VfsError::PureViolation(_))
    ));
    assert!(vfs.referenced_paks().is_empty());
}

#[test]
fn pk3_checksum_skips_zero_byte_files_like_fs_load_zip_file() {
    let tmp = TestDir::new("zero_byte_checksum");
    let pk3_path = tmp.path().join("etmain/zero.pk3");
    let a = b"alpha";
    write_synthetic_pk3(
        &pk3_path,
        &["scripts/"],
        &[
            ("scripts/a.shader", a, CompressionMethod::Deflated),
            (
                "scripts/empty_stored.shader",
                b"",
                CompressionMethod::Stored,
            ),
            (
                "scripts/empty_deflated.shader",
                b"",
                CompressionMethod::Deflated,
            ),
        ],
    );
    let expected = com_block_checksum(&encode_crc32_table(&[crc32_bytes(a)])) as i32;
    let vfs = Vfs::mount(VfsConfig::new(tmp.path(), tmp.path(), "etmain")).unwrap();
    let paks = vfs.paks();
    assert_eq!(paks[0].checksum, expected);
    assert_eq!(paks[0].entry_count, 3);
    assert_eq!(pk3_file_checksum(&pk3_path).unwrap(), expected);
    // 0-byte files remain readable.
    assert!(
        vfs.read_bytes("scripts/empty_stored.shader")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn cp_module_checksums_follow_sv_paks_order_and_root_level_modules() {
    let tmp = TestDir::new("cp_modules");
    let base = tmp.path().join("base");
    let home = tmp.path().join("home");
    let dll = CompressionMethod::Stored;
    // Locally `zzz_mod` outranks `aaa_bin`, but the server lists `aaa_bin` first.
    write_synthetic_pk3(
        &base.join("etmain/aaa_bin.pk3"),
        &[],
        &[
            ("cgame_mp_x86.dll", b"cgame-a", dll),
            ("ui_mp_x86.dll", b"ui-a", dll),
        ],
    );
    write_synthetic_pk3(
        &base.join("etmain/zzz_mod.pk3"),
        &[],
        &[
            ("cgame_mp_x86.dll", b"cgame-z", dll),
            ("ui_mp_x86.dll", b"ui-z", dll),
        ],
    );
    // Only nested copies: never a module pak.
    write_synthetic_pk3(
        &base.join("etmain/nested.pk3"),
        &[],
        &[
            ("bin/cgame_mp_x86.dll", b"nested-cgame", dll),
            ("bin/ui_mp_x86.dll", b"nested-ui", dll),
        ],
    );
    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();
    let pak = |name: &str| vfs.paks().into_iter().find(|p| p.name == name).unwrap();
    let (aaa, zzz, nested) = (pak("aaa_bin"), pak("zzz_mod"), pak("nested"));

    vfs.set_pure_server(7, &[aaa.checksum, zzz.checksum], &[]);
    let aaa_pure = vfs
        .paks()
        .into_iter()
        .find(|p| p.name == "aaa_bin")
        .unwrap();
    assert_eq!(vfs.cgame_pak_pure_checksum(), Some(aaa_pure.pure_checksum));
    assert_eq!(vfs.ui_pak_pure_checksum(), Some(aaa_pure.pure_checksum));

    vfs.set_pure_server(7, &[nested.checksum], &[]);
    assert_eq!(vfs.cgame_pak_pure_checksum(), None);
    assert_eq!(vfs.ui_pak_pure_checksum(), None);
}

#[test]
fn forged_entry_size_is_refused_instead_of_allocated() {
    let tmp = TestDir::new("zip_bomb");
    let pk3_path = tmp.path().join("etmain/evil.pk3");
    write_synthetic_pk3(
        &pk3_path,
        &[],
        &[(
            "scripts/evil.shader",
            b"textures/evil { }",
            CompressionMethod::Deflated,
        )],
    );
    // Claim ~3.75 GiB uncompressed in both the local and the central header.
    let mut bytes = fs::read(&pk3_path).unwrap();
    let forged = 0xF000_0000u32.to_le_bytes();
    assert_eq!(&bytes[..4], b"PK\x03\x04");
    bytes[22..26].copy_from_slice(&forged);
    let central = bytes
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .expect("central directory header");
    bytes[central + 24..central + 28].copy_from_slice(&forged);
    fs::write(&pk3_path, &bytes).unwrap();
    assert!(u64::from(0xF000_0000u32) > MAX_PK3_ENTRY_BYTES);

    let vfs = Vfs::mount(VfsConfig::new(tmp.path(), tmp.path(), "etmain")).unwrap();
    assert!(matches!(
        vfs.read_bytes("scripts/evil.shader"),
        Err(VfsError::EntryTooLarge { .. })
    ));
}

/// The user's install (`ETGOLD_ET_DIR`, default `~/etlegacy`), like the live harness.
fn local_et_dir() -> PathBuf {
    std::env::var_os("ETGOLD_ET_DIR").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("etlegacy"),
        PathBuf::from,
    )
}

#[test]
fn optional_local_etlegacy_pak0_mount_and_checksum() {
    let pak0 = local_et_dir().join("etmain/pak0.pk3");
    let pak0_path = pak0.as_path();
    if !pak0_path.is_file() {
        let required = std::env::var("ETGOLD_REQUIRE_LIVE").is_ok_and(|v| v.trim() == "1");
        assert!(!required, "ETGOLD_REQUIRE_LIVE=1 but no {}", pak0.display());
        eprintln!(
            "SKIP optional_local_etlegacy_pak0_mount_and_checksum: no {}",
            pak0.display()
        );
        return;
    }

    let tmp = TestDir::new("real_pak0");
    let mut vfs = Vfs::mount(VfsConfig::new(tmp.path(), tmp.path(), "etmain")).unwrap();
    let info = vfs.mount_pk3(pak0_path).expect("mount real pak0.pk3");

    assert_eq!(info.name, "pak0");
    assert_eq!(info.game_dir, "etmain");
    assert!(info.entry_count > 1000);
    // Exact ground-truth checksum reported by ET:Legacy etlded.x86_64 sv_paks for stock pak0.pk3:
    assert_eq!(info.checksum, -1_721_695_896);

    let feed = 0x1357_2468u32;
    vfs.set_pure_server(feed, &[info.checksum], &["pak0".to_owned()]);
    let updated = vfs.paks().into_iter().next().unwrap();
    assert_ne!(updated.pure_checksum, info.checksum);

    let shaders = vfs.list_files("scripts", Some(".shader")).unwrap();
    assert!(!shaders.is_empty());
    let first_shader = vfs.read_bytes(&shaders[0]).unwrap();
    assert!(!first_shader.is_empty());
    // Shader scripts do not reference a pak (`FS_FOpenFileReadDir` blacklist); a map does.
    assert!(vfs.referenced_paks().is_empty());
    let maps = vfs.list_files("maps", Some(".bsp")).unwrap();
    assert!(!maps.is_empty());
    assert!(!vfs.read_bytes(&maps[0]).unwrap().is_empty());
    assert_eq!(vfs.referenced_paks(), vec![info.checksum]);
    let expected_digest = (feed as i32) ^ updated.pure_checksum ^ 1;
    assert_eq!(
        vfs.build_cp_command(1),
        format!("cp 1 @ {} {expected_digest}", updated.pure_checksum)
    );
}
