//! Comprehensive unit and integration tests for `etgold-vfs`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use etgold_vfs::{
    DLCACHE_DIR, DownloadProgress, HttpDownloadConfig, HttpDownloader, MAX_PK3_ENTRY_BYTES,
    Pk3DownloadTarget, PureState, UdpBlockStatus, UdpDownloadSession, Vfs, VfsConfig, VfsError,
    com_block_checksum, com_block_checksum_key, crc32_bytes, encode_crc32_table, is_public_ip,
    normalize_vfs_dir, normalize_vfs_path, pk3_file_checksum, sanitize_download_path,
    sanitize_local_download_path, validate_http_url,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Minimal std-only temporary directory guard (no external dev-dependency needed).
struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "etgold-vfs-test-{}-{}-{}",
            label,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("failed to create temp test directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Write a synthetic `.pk3` (ZIP) archive to `path` containing optional directory entries and
/// file entries `(name, bytes, compression)`.
fn write_synthetic_pk3(path: &Path, dirs: &[&str], files: &[(&str, &[u8], CompressionMethod)]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs for pk3");
    }
    let file = File::create(path).expect("create pk3 file");
    let mut writer = ZipWriter::new(file);

    for &dir in dirs {
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.add_directory(dir, opts).expect("add dir to pk3");
    }
    for &(name, data, method) in files {
        let opts = SimpleFileOptions::default().compression_method(method);
        writer.start_file(name, opts).expect("start file in pk3");
        writer.write_all(data).expect("write file payload to pk3");
    }

    writer.finish().expect("finish synthetic pk3");
}

/// Build an in-memory `.pk3` byte buffer for HTTP/UDP transfer tests.
fn build_pk3_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(name, data) in files {
            writer.start_file(name, opts).expect("start file");
            writer.write_all(data).expect("write file");
        }
        writer.finish().expect("finish zip");
    }
    cursor.into_inner()
}

fn write_loose(root: &Path, rel: &str, data: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create loose parent dir");
    }
    fs::write(full, data).expect("write loose file");
}

// Layered PK3 VFS, path normalization, precedence, and hot-mount.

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

// sv_pure 1 MD4/CRC32 checksums, PureState, read filtering, and `cp`.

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

// Download path sanitization, HTTP autodownload, and UDP reassembly.

#[test]
fn sanitize_download_path_accepts_community_pak_names() {
    for good in [
        "etmain/~server_pack.pk3",
        "etmain/map+(v2).PK3",
        "etmain/PAK0.PK3",
        "etmain/pak0.Pk3",
        "legacy/!first.pk3",
        "etmain/a@b#c$d%e^f=g,h.pk3",
    ] {
        assert_eq!(
            sanitize_download_path(good).unwrap(),
            PathBuf::from(good),
            "{good}"
        );
    }
    assert!(etgold_vfs::is_valid_download_segment("~server_pack"));
    assert!(etgold_vfs::is_valid_download_segment("map+(v2)"));
    assert!(!etgold_vfs::is_valid_download_segment("..~"));
    assert!(!etgold_vfs::is_valid_download_segment("a/b"));
    assert!(!etgold_vfs::is_valid_download_segment("a\\b"));
}

#[test]
fn sanitize_download_path_strict_security_checks() {
    assert_eq!(
        sanitize_download_path("etmain/pak0.pk3").unwrap(),
        PathBuf::from("etmain").join("pak0.pk3")
    );
    assert_eq!(
        sanitize_download_path("legacy/etl_bin_v2.83-rc1.pk3").unwrap(),
        PathBuf::from("legacy").join("etl_bin_v2.83-rc1.pk3")
    );

    for bad in [
        "",
        "pak0.pk3",
        "/etmain/pak0.pk3",
        "etmain/pak0.pk3/",
        "etmain/sub/pak0.pk3",
        "../etmain/pak0.pk3",
        "etmain/../pak0.pk3",
        "../evil.pk3",
        "etmain/..evil.pk3",
        "etmain/a..b.pk3",
        ".hidden/pak0.pk3",
        "etmain/.hidden.pk3",
        "etmain/.pk3",
        "etmain/cgame.so",
        "etmain/cgame.dll",
        "etmain/autoexec.cfg",
        "etmain\\pak0.pk3",
        "C:/evil.pk3",
        "C:etmain/evil.pk3",
        "etmain/evil.pk3\0",
        "etmain/evil map.pk3",
        "etmain//pak0.pk3",
        "etmain/evil:map.pk3",
        "etmain/evil<map.pk3",
        "etmain/evil>map.pk3",
        "etmain/evil\"map.pk3",
        "etmain/evil|map.pk3",
        "etmain/evil?map.pk3",
        "etmain/evil*map.pk3",
        "etmain/evil\tmap.pk3",
        "etmain/evil\u{1}map.pk3",
        "etmain/évil.pk3",
        "etmain/~server_pack.zip",
    ] {
        assert!(
            matches!(
                sanitize_download_path(bad),
                Err(VfsError::UnsafeDownloadPath { .. })
            ),
            "expected UnsafeDownloadPath for {bad:?}"
        );
    }
}

#[test]
fn http_downloader_streams_atomic_pk3_reports_progress_and_enforces_guards() {
    let tmp = TestDir::new("http_dl");
    let home = tmp.path().join("home");
    let payload = build_pk3_bytes(&[("maps/http_test.bsp", &vec![b'X'; 48 * 1024])]);

    // Spin up a minimal localhost HTTP/1.1 server serving the synthetic PK3.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind localhost");
    let addr = listener.local_addr().unwrap();
    let served = payload.clone();

    let server = thread::spawn(move || {
        // Handle 3 requests: (1) normal download, (2) oversized check, (3) cancelled mid-stream.
        for req_idx in 0..3 {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf);

            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                served.len()
            );
            let _ = stream.write_all(header.as_bytes());
            if req_idx == 2 {
                // Trickle in chunks so the cancellation callback triggers mid-download.
                for chunk in served.chunks(4096) {
                    if stream.write_all(chunk).is_err() {
                        break;
                    }
                    let _ = stream.flush();
                    thread::sleep(Duration::from_millis(5));
                }
            } else {
                let _ = stream.write_all(&served);
            }
        }
    });

    let base_url = format!("http://{addr}/files");

    // 1. Successful download with progress reporting + hot-mount verification.
    // The test server is on loopback, i.e. a LAN game.
    let downloader = HttpDownloader::new(HttpDownloadConfig {
        max_bytes: 1024 * 1024,
        referer: Some("ET://127.0.0.1:27960".to_owned()),
        allow_private_hosts: true,
        ..HttpDownloadConfig::default()
    });
    let cancel = AtomicBool::new(false);
    let mut progress_events: Vec<DownloadProgress> = Vec::new();
    let downloaded_path = downloader
        .download_pk3(&base_url, "etmain/http_map.pk3", &home, &cancel, |p| {
            progress_events.push(p.clone())
        })
        .expect("HTTP download should succeed");

    assert_eq!(downloaded_path, home.join("etmain/http_map.pk3"));
    assert!(downloaded_path.is_file());
    assert!(!home.join("etmain/http_map.pk3.tmp").exists());
    assert_eq!(fs::read(&downloaded_path).unwrap(), payload);
    assert!(!progress_events.is_empty());
    let last = progress_events.last().unwrap();
    assert_eq!(last.file, "etmain/http_map.pk3");
    assert_eq!(last.bytes_received, payload.len() as u64);
    assert_eq!(last.total_bytes, Some(payload.len() as u64));

    // Hot-mount the downloaded PK3 into Vfs and read its entry.
    let mut vfs = Vfs::mount(VfsConfig::new(&home, &home, "etmain")).unwrap();
    let info = vfs.mount_pk3(&downloaded_path).unwrap();
    assert_eq!(info.entry_count, 1);
    assert_eq!(
        vfs.read_bytes("maps/http_test.bsp").unwrap().len(),
        48 * 1024
    );

    // 2. Max size guard rejects oversized file before writing final target.
    let tiny_downloader = HttpDownloader::new(HttpDownloadConfig {
        max_bytes: 16,
        allow_private_hosts: true,
        ..HttpDownloadConfig::default()
    });
    let err = tiny_downloader
        .download_pk3(&base_url, "etmain/too_big.pk3", &home, &cancel, |_| {})
        .unwrap_err();
    assert!(matches!(err, VfsError::DownloadTooLarge { .. }));
    assert!(!home.join("etmain/too_big.pk3").exists());
    assert!(!home.join("etmain/too_big.pk3.tmp").exists());

    // 3. Cancellation flag aborts in-flight download and cleans up .tmp file.
    let cancel_mid = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel_mid);
    let err = downloader
        .download_pk3(
            &base_url,
            "etmain/cancelled.pk3",
            &home,
            &cancel_mid,
            move |_| {
                cancel_trigger.store(true, Ordering::Relaxed);
            },
        )
        .unwrap_err();
    assert!(matches!(err, VfsError::DownloadCancelled));
    assert!(!home.join("etmain/cancelled.pk3").exists());
    assert!(!home.join("etmain/cancelled.pk3.tmp").exists());

    // 4. Reject non-HTTP(S) URL schemes and unsafe paths without touching network.
    assert!(matches!(
        downloader.download_pk3("file:///etc", "etmain/a.pk3", &home, &cancel, |_| {}),
        Err(VfsError::InvalidUrl { .. })
    ));
    assert!(matches!(
        downloader.download_pk3(&base_url, "../evil.pk3", &home, &cancel, |_| {}),
        Err(VfsError::UnsafeDownloadPath { .. })
    ));

    server.join().expect("server thread finished cleanly");
}

#[test]
fn udp_download_session_reassembles_blocks_handles_dups_ooo_and_cleanup() {
    let tmp = TestDir::new("udp_dl");
    let home = tmp.path().join("home");
    let pk3_bytes = build_pk3_bytes(&[("scripts/udp.shader", b"udp-delivered-shader")]);

    // Reject unsafe paths immediately.
    assert!(matches!(
        UdpDownloadSession::start(&home, "../escape.pk3", 1024 * 1024),
        Err(VfsError::UnsafeDownloadPath { .. })
    ));

    let mut session = UdpDownloadSession::start(&home, "legacy/udp_map.pk3", 1024 * 1024).unwrap();
    assert_eq!(session.expected_block(), 0);
    assert!(session.tmp_path().exists());
    assert!(!session.target_path().exists());

    let chunks: Vec<&[u8]> = pk3_bytes.chunks(64).collect();
    assert!(chunks.len() >= 2);

    // Block 0 accepted.
    assert_eq!(
        session.receive_block(0, chunks[0]).unwrap(),
        UdpBlockStatus::InProgress {
            next_block: 1,
            bytes_received: chunks[0].len() as u64,
        }
    );

    // Duplicate block 0 ignored gracefully.
    assert_eq!(
        session.receive_block(0, chunks[0]).unwrap(),
        UdpBlockStatus::Duplicate { expected_block: 1 }
    );

    // Out-of-order block 5 returns error without killing the session.
    assert!(matches!(
        session.receive_block(5, b"future"),
        Err(VfsError::UnexpectedDownloadBlock {
            expected: 1,
            got: 5
        })
    ));
    assert_eq!(session.expected_block(), 1);

    // Remaining sequential blocks succeed.
    for (idx, chunk) in chunks.iter().enumerate().skip(1) {
        let status = session.receive_block(idx as u32, chunk).unwrap();
        assert!(matches!(status, UdpBlockStatus::InProgress { .. }));
    }

    // Empty block signals EOF -> atomic rename .tmp -> .pk3.
    let eof_block = chunks.len() as u32;
    let done = session.receive_block(eof_block, &[]).unwrap();
    assert_eq!(
        done,
        UdpBlockStatus::Completed {
            path: home.join("legacy/udp_map.pk3"),
            bytes_received: pk3_bytes.len() as u64,
        }
    );
    assert!(session.is_completed());
    assert!(!session.tmp_path().exists());
    assert_eq!(fs::read(session.target_path()).unwrap(), pk3_bytes);

    // Hot-mount the UDP-assembled PK3 to verify end-to-end ZIP integrity.
    let mut vfs = Vfs::mount(VfsConfig::new(&home, &home, "legacy")).unwrap();
    vfs.mount_pk3(session.target_path()).unwrap();
    assert_eq!(
        vfs.read_string("scripts/udp.shader").unwrap(),
        "udp-delivered-shader"
    );

    // Dropping an incomplete session removes its .tmp file automatically.
    let tmp_path = {
        let mut abandoned = UdpDownloadSession::start(&home, "legacy/partial.pk3", 1024).unwrap();
        abandoned.receive_block(0, b"partial-data").unwrap();
        assert!(abandoned.tmp_path().exists());
        abandoned.tmp_path().to_path_buf()
    };
    assert!(!tmp_path.exists());
    assert!(!home.join("legacy/partial.pk3").exists());
}

/// One canned HTTP/1.1 response per accepted connection; returns the captured request heads.
fn serve_http(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind localhost");
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            requests.push(String::from_utf8_lossy(&req_buf[..n]).into_owned());
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
        requests
    });
    (format!("127.0.0.1:{}", addr.port()), handle)
}

fn http_ok(body: &[u8], content_length: usize) -> Vec<u8> {
    let mut out =
        format!("HTTP/1.1 200 OK\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n")
            .into_bytes();
    out.extend_from_slice(body);
    out
}

fn http_redirect(location: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .into_bytes()
}

fn lan_downloader() -> HttpDownloader {
    HttpDownloader::new(HttpDownloadConfig {
        allow_private_hosts: true,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        ..HttpDownloadConfig::default()
    })
}

#[test]
fn http_downloader_fetches_community_pak_names_with_percent_encoded_url() {
    let tmp = TestDir::new("http_community_name");
    let home = tmp.path().join("home");
    let payload = build_pk3_bytes(&[("maps/x.bsp", b"bsp")]);
    let (host, server) = serve_http(vec![http_ok(&payload, payload.len())]);
    let cancel = AtomicBool::new(false);
    let path = lan_downloader()
        .download_pk3(
            &format!("http://{host}/files"),
            "etmain/~pack+(v2)#1%^.PK3",
            &home,
            &cancel,
            |_| {},
        )
        .expect("community pak name downloads");
    assert_eq!(path, home.join("etmain/~pack+(v2)#1%^.PK3"));
    assert_eq!(fs::read(&path).unwrap(), payload);
    let requests = server.join().unwrap();
    assert!(
        requests[0].starts_with("GET /files/etmain/~pack+(v2)%231%25%5E.PK3 HTTP/1.1"),
        "{}",
        requests[0]
    );
}

#[test]
fn http_downloader_blocks_ssrf_destinations_and_malformed_base_urls() {
    let tmp = TestDir::new("ssrf");
    let home = tmp.path().join("home");
    let cancel = AtomicBool::new(false);
    let public_only = HttpDownloader::default();
    for base in [
        "http://127.0.0.1:8080/files",
        "http://localhost/files",
        "http://[::1]/files",
        "http://[::ffff:127.0.0.1]/files",
        "http://169.254.169.254/latest",
        "http://10.1.2.3/files",
        "http://172.16.0.1/files",
        "http://192.168.1.1/files",
        "http://0.0.0.0/files",
        "http://[fd00::1]/files",
        "http://[fe80::1]/files",
    ] {
        let err = public_only
            .download_pk3(base, "etmain/a.pk3", &home, &cancel, |_| {})
            .unwrap_err();
        assert!(
            matches!(err, VfsError::InvalidUrl { .. }),
            "{base} must be refused, got {err}"
        );
    }
    for base in [
        "http://127.0.0.1:8080/internal?x=",
        "http://dl.example.com/#",
        "http://user:pw@dl.example.com/et",
        "http://dl.example.com@127.0.0.1/et",
        "http://dl example.com/et",
        "http://dl.example.com:99999/et",
        "file:///etc",
        "http://",
    ] {
        assert!(validate_http_url(base).is_err(), "{base} must be rejected");
    }
    assert!(validate_http_url("https://dl.example.com:8443/et/").is_ok());
    assert!(validate_http_url("http://[2001:4860::8888]/et").is_ok());
    assert!(!home.exists(), "nothing may be written for refused URLs");

    for public in ["1.1.1.1", "8.8.8.8", "2606:4700:4700::1111"] {
        assert!(is_public_ip(public.parse().unwrap()), "{public}");
    }
    for private in [
        "127.0.0.1",
        "10.0.0.1",
        "100.64.0.1",
        "169.254.169.254",
        "192.168.0.1",
        "224.0.0.1",
        "255.255.255.255",
        "::1",
        "::",
        "fc00::1",
        "fe80::1",
        "::ffff:10.0.0.1",
        "64:ff9b::7f00:1",
    ] {
        assert!(!is_public_ip(private.parse().unwrap()), "{private}");
    }
}

#[test]
fn http_downloader_revalidates_redirect_hops() {
    let tmp = TestDir::new("http_redirect");
    let home = tmp.path().join("home");
    let cancel = AtomicBool::new(false);
    let payload = build_pk3_bytes(&[("maps/redirected.bsp", b"via-redirect")]);
    let checksum = {
        let probe = tmp.path().join("probe.pk3");
        fs::write(&probe, &payload).unwrap();
        pk3_file_checksum(&probe).unwrap()
    };

    // 1. Relative redirect on the same host is followed; the referer is sent on every hop and
    //    the remote / local names may differ.
    let (host, server) = serve_http(vec![
        http_redirect("/mirror/etmain/map.pk3"),
        http_ok(&payload, payload.len()),
    ]);
    let downloader = HttpDownloader::new(HttpDownloadConfig {
        allow_private_hosts: true,
        referer: Some("ET://203.0.113.7:27960".to_owned()),
        ..HttpDownloadConfig::default()
    });
    let target = Pk3DownloadTarget {
        remote: "etmain/map.pk3",
        local: "etmain/map.0badf00d.pk3",
        expected_size: Some(payload.len() as u64),
        expected_checksum: Some(checksum),
    };
    let base = format!("http://{host}/base");
    let path = downloader
        .download_pk3_to(&base, &target, &home, &cancel, |_| {})
        .expect("redirected download");
    assert_eq!(path, home.join("etmain/map.0badf00d.pk3"));
    assert!(!home.join("etmain/map.pk3").exists());
    let requests = server.join().unwrap();
    assert!(requests[0].starts_with("GET /base/etmain/map.pk3 "));
    assert!(requests[1].starts_with("GET /mirror/etmain/map.pk3 "));
    for request in &requests {
        assert!(request.contains("ET://203.0.113.7:27960"), "{request}");
    }

    // 2. Redirect hops with userinfo or non-HTTP schemes are refused.
    for location in [
        format!("http://user@{host}/etmain/x.pk3"),
        "ftp://example.com/etmain/x.pk3".to_owned(),
    ] {
        let (host, server) = serve_http(vec![http_redirect(&location)]);
        let base = format!("http://{host}");
        let err = lan_downloader()
            .download_pk3(&base, "etmain/x.pk3", &home, &cancel, |_| {})
            .unwrap_err();
        assert!(
            matches!(err, VfsError::InvalidUrl { .. }),
            "{location}: {err}"
        );
        server.join().unwrap();
    }

    // 3. Endless redirects stop at `max_redirects`.
    let (host, server) = serve_http(vec![
        http_redirect("/a/etmain/x.pk3"),
        http_redirect("/b/etmain/x.pk3"),
    ]);
    let limited = HttpDownloader::new(HttpDownloadConfig {
        allow_private_hosts: true,
        max_redirects: 1,
        ..HttpDownloadConfig::default()
    });
    let base = format!("http://{host}");
    let err = limited
        .download_pk3(&base, "etmain/x.pk3", &home, &cancel, |_| {})
        .unwrap_err();
    assert!(matches!(err, VfsError::DownloadProtocol(_)), "{err}");
    server.join().unwrap();
    assert!(!home.join("etmain/x.pk3").exists());
}

#[test]
fn http_downloader_verifies_size_zip_and_checksum_before_installing() {
    let tmp = TestDir::new("http_verify");
    let home = tmp.path().join("home");
    let cancel = AtomicBool::new(false);
    let payload = build_pk3_bytes(&[("maps/verify.bsp", b"verify-me")]);
    let html = b"<html><body>404 Not Found</body></html>".to_vec();

    // HTML error page served with 200 OK, empty body, truncated body, wrong checksum.
    let (host, server) = serve_http(vec![
        http_ok(&html, html.len()),
        http_ok(&[], 0),
        http_ok(&payload[..payload.len() / 2], payload.len()),
        http_ok(&payload, payload.len()),
    ]);
    let base = format!("http://{host}");
    let downloader = lan_downloader();
    let checksums = [None, None, None, Some(0x0bad_cafe)];
    for (i, expected_checksum) in checksums.into_iter().enumerate() {
        let local = format!("etmain/bad{i}.pk3");
        let target = Pk3DownloadTarget {
            remote: "etmain/verify.pk3",
            local: &local,
            expected_size: None,
            expected_checksum,
        };
        let result = downloader.download_pk3_to(&base, &target, &home, &cancel, |_| {});
        assert!(result.is_err(), "case {i} must fail");
        if i == 3 {
            assert!(matches!(result, Err(VfsError::ChecksumMismatch { .. })));
        }
        assert!(!home.join(&local).exists(), "case {i} installed a bad pak");
        assert!(!home.join(format!("{local}.tmp")).exists());
    }
    server.join().unwrap();
}

#[test]
fn udp_download_session_verifies_size_and_checksum() {
    let tmp = TestDir::new("udp_verify");
    let home = tmp.path().join("home");
    let payload = build_pk3_bytes(&[("scripts/udp.shader", b"verified")]);

    // Announced size larger than what arrived.
    let mut short = UdpDownloadSession::start(&home, "etmain/short.pk3", 1024 * 1024).unwrap();
    short
        .set_expected_size(Some(payload.len() as u64 + 1))
        .unwrap();
    short.receive_block(0, &payload).unwrap();
    assert!(matches!(
        short.receive_block(1, &[]),
        Err(VfsError::IncompleteDownload { .. })
    ));
    assert!(!home.join("etmain/short.pk3").exists());
    assert!(!short.tmp_path().exists());

    // Wrong checksum.
    let mut wrong = UdpDownloadSession::start(&home, "etmain/wrong.pk3", 1024 * 1024).unwrap();
    wrong.set_expected_checksum(Some(0x1234));
    wrong.receive_block(0, &payload).unwrap();
    assert!(matches!(
        wrong.receive_block(1, &[]),
        Err(VfsError::ChecksumMismatch { .. })
    ));
    assert!(!home.join("etmain/wrong.pk3").exists());

    // Announced size above the limit fails up front.
    let mut huge = UdpDownloadSession::start(&home, "etmain/huge.pk3", 1024).unwrap();
    assert!(matches!(
        huge.set_expected_size(Some(4096)),
        Err(VfsError::DownloadTooLarge { .. })
    ));
    assert!(!huge.tmp_path().exists());

    // Matching size and checksum installs the pak.
    let checksum = {
        let probe = tmp.path().join("probe.pk3");
        fs::write(&probe, &payload).unwrap();
        pk3_file_checksum(&probe).unwrap()
    };
    let mut good = UdpDownloadSession::start(&home, "etmain/good.pk3", 1024 * 1024).unwrap();
    good.set_expected_size(Some(payload.len() as u64)).unwrap();
    good.set_expected_checksum(Some(checksum));
    good.receive_block(0, &payload).unwrap();
    assert!(matches!(
        good.receive_block(1, &[]),
        Ok(UdpBlockStatus::Completed { .. })
    ));
    assert_eq!(fs::read(home.join("etmain/good.pk3")).unwrap(), payload);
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

// Optional real-asset sanity check (runs only if local ET:Legacy pak0.pk3 exists).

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

#[test]
fn sanitize_local_download_path_allows_dlcache_only() {
    assert_eq!(
        sanitize_local_download_path("etmain/dlcache/radar_xmas.pk3").unwrap(),
        PathBuf::from("etmain")
            .join(DLCACHE_DIR)
            .join("radar_xmas.pk3")
    );
    assert_eq!(
        sanitize_local_download_path("legacy/dlcache/legacy_v2.83.pk3").unwrap(),
        PathBuf::from("legacy")
            .join(DLCACHE_DIR)
            .join("legacy_v2.83.pk3")
    );
    assert_eq!(
        sanitize_local_download_path("etmain/pak3.pk3").unwrap(),
        PathBuf::from("etmain").join("pak3.pk3")
    );

    // Remote download path sanitization stays strictly 2-segment.
    assert!(sanitize_download_path("etmain/dlcache/radar_xmas.pk3").is_err());

    for bad in [
        "etmain/other/radar_xmas.pk3",
        "etmain/DLCACHE/radar_xmas.pk3",
        "etmain/dlcache/nested/radar_xmas.pk3",
        "etmain/dlcache/../radar_xmas.pk3",
        "etmain/dlcache/.hidden.pk3",
        "etmain/dlcache/radar_xmas.zip",
    ] {
        assert!(
            matches!(
                sanitize_local_download_path(bad),
                Err(VfsError::UnsafeDownloadPath { .. })
            ),
            "expected UnsafeDownloadPath for {bad:?}"
        );
    }
}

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
