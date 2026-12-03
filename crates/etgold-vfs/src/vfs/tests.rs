use super::read::read_references_pak;
use super::*;

#[test]
fn only_asset_reads_reference_a_pak() {
    for path in [
        "maps/oasis.bsp",
        "models/players/hud/head.md3",
        "textures/common/caulk.tga",
        "sound/world/alarm.wav",
        "cgame.mp.x86_64.so",
        "ui_mp_x86.dll",
        "maps/oasis.script",
    ] {
        assert!(read_references_pak(path), "{path} should reference its pak");
    }
    for path in [
        "scripts/common.shader",
        "scripts/oasis.arena",
        "maps/oasis_tc.txt",
        "autoexec.cfg",
        "ui/hud.config",
        "botfiles/bot.bot",
        "ui/main.menu",
        "scripts/oasis.campaign",
        "levelshots/oasis.tga",
        "levelshots/oasis_cc_automap.tga",
        "qagame.mp.x86_64.so",
        "qagame_mp_x86.dll",
    ] {
        assert!(
            !read_references_pak(path),
            "{path} must not reference its pak"
        );
    }
}

#[cfg(unix)]
#[test]
fn walk_loose_dir_skips_symlink_cycles() {
    let dir = std::env::temp_dir().join(format!(
        "etgold-vfs-symlink-cycle-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let sub = dir.join("etmain/a/sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(dir.join("etmain/a/ok.txt"), b"ok").unwrap();
    std::os::unix::fs::symlink(dir.join("etmain/a"), sub.join("loop")).unwrap();

    let vfs = Vfs::mount(VfsConfig::new(&dir, &dir, "etmain")).unwrap();
    let files = vfs.list_files_recursive("", None).unwrap();
    assert_eq!(files, vec!["a/ok.txt"]);

    let _ = fs::remove_dir_all(&dir);
}

struct TempVfsDir(PathBuf);

impl TempVfsDir {
    fn new(label: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "etgold-vfs-override-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write_pk3(&self, rel_path: &str, entries: &[(&str, &[u8])]) -> i32 {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

        let full = self.0.join(rel_path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let file = fs::File::create(&full).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(name, bytes) in entries {
            writer.start_file(name, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        pk3_file_checksum(&full).unwrap()
    }
}

impl Drop for TempVfsDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn priority_override_selects_glb_in_same_pk3() {
    let dir = TempVfsDir::new("same-pk3");
    dir.write_pk3(
        "etmain/pak_override.pk3",
        &[
            ("models/multiplayer/medpack/medpack.md3", b"md3-bytes"),
            ("models/multiplayer/medpack/medpack.glb", b"glb-bytes"),
        ],
    );
    let vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();

    let md3_prio = vfs
        .priority("models/multiplayer/medpack/medpack.md3")
        .unwrap();
    let glb_prio = vfs
        .priority("models/multiplayer/medpack/medpack.glb")
        .unwrap();
    assert_eq!(md3_prio, glb_prio);
    assert!(glb_prio.is_at_least(md3_prio));

    let got = vfs
        .read_priority_override(
            "models/multiplayer/medpack/medpack.glb",
            &[
                "models/multiplayer/medpack/medpack.md3",
                "models/multiplayer/medpack/medpack.mdc",
            ],
        )
        .unwrap();
    assert_eq!(got.as_deref(), Some(b"glb-bytes".as_slice()));
}

#[test]
fn priority_override_higher_pk3_glb_beats_lower_pk3_md3() {
    let dir = TempVfsDir::new("high-glb");
    dir.write_pk3(
        "etmain/pak0.pk3",
        &[("models/multiplayer/medpack/medpack.md3", b"stock-md3")],
    );
    dir.write_pk3(
        "etmain/zzz_hd.pk3",
        &[("models/multiplayer/medpack/medpack.glb", b"hd-glb")],
    );
    let vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();

    let got = vfs
        .read_priority_override(
            "models/multiplayer/medpack/medpack.glb",
            &[
                "models/multiplayer/medpack/medpack.md3",
                "models/multiplayer/medpack/medpack.mdc",
            ],
        )
        .unwrap();
    assert_eq!(got.as_deref(), Some(b"hd-glb".as_slice()));
}

#[test]
fn priority_override_lower_pk3_glb_does_not_shadow_higher_pk3_md3_or_mdc() {
    let dir = TempVfsDir::new("low-glb");
    dir.write_pk3(
        "etmain/pak1_hd.pk3",
        &[
            ("models/multiplayer/medpack/medpack.glb", b"old-glb"),
            ("models/mapobjects/crate/crate.glb", b"old-crate-glb"),
        ],
    );
    dir.write_pk3(
        "etmain/zzz_server.pk3",
        &[
            ("models/multiplayer/medpack/medpack.md3", b"server-md3"),
            ("models/mapobjects/crate/crate.mdc", b"server-mdc"),
        ],
    );
    let vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();

    let medpack = vfs
        .read_priority_override(
            "models/multiplayer/medpack/medpack.glb",
            &[
                "models/multiplayer/medpack/medpack.md3",
                "models/multiplayer/medpack/medpack.mdc",
            ],
        )
        .unwrap();
    assert_eq!(medpack, None);

    let crate_override = vfs
        .read_priority_override(
            "models/mapobjects/crate/crate.glb",
            &[
                "models/mapobjects/crate/crate.md3",
                "models/mapobjects/crate/crate.mdc",
            ],
        )
        .unwrap();
    assert_eq!(crate_override, None);
}

#[test]
fn priority_override_respects_sv_pure_list_and_order() {
    let dir = TempVfsDir::new("pure-glb");
    let stock_crc = dir.write_pk3(
        "etmain/pak0.pk3",
        &[("models/multiplayer/medpack/medpack.md3", b"stock-md3")],
    );
    let mod_crc = dir.write_pk3(
        "etmain/mod_pack.pk3",
        &[("models/multiplayer/medpack/medpack.glb", b"pure-glb")],
    );
    let _unpure_crc = dir.write_pk3(
        "etmain/zzz_local_unpure.pk3",
        &[("models/multiplayer/medpack/medpack.glb", b"unpure-glb")],
    );

    let mut vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();

    // Pure server only authorizes pak0: local unpure zzz_local_unpure.pk3 GLB is ignored.
    vfs.set_pure_server(12345, &[stock_crc], &["etmain/pak0".to_owned()]);
    assert_eq!(vfs.priority("models/multiplayer/medpack/medpack.glb"), None);
    let got = vfs
        .read_priority_override(
            "models/multiplayer/medpack/medpack.glb",
            &[
                "models/multiplayer/medpack/medpack.md3",
                "models/multiplayer/medpack/medpack.mdc",
            ],
        )
        .unwrap();
    assert_eq!(got, None);

    // Pure server puts mod_pack ahead of pak0: pure GLB overrides stock MD3.
    vfs.set_pure_server(
        12345,
        &[mod_crc, stock_crc],
        &["etmain/mod_pack".to_owned(), "etmain/pak0".to_owned()],
    );
    let got = vfs
        .read_priority_override(
            "models/multiplayer/medpack/medpack.glb",
            &[
                "models/multiplayer/medpack/medpack.md3",
                "models/multiplayer/medpack/medpack.mdc",
            ],
        )
        .unwrap();
    assert_eq!(got.as_deref(), Some(b"pure-glb".as_slice()));

    // Pure server puts pak0 ahead of mod_pack: lower-priority pure GLB does not shadow MD3.
    vfs.set_pure_server(
        12345,
        &[stock_crc, mod_crc],
        &["etmain/pak0".to_owned(), "etmain/mod_pack".to_owned()],
    );
    let got = vfs
        .read_priority_override(
            "models/multiplayer/medpack/medpack.glb",
            &[
                "models/multiplayer/medpack/medpack.md3",
                "models/multiplayer/medpack/medpack.mdc",
            ],
        )
        .unwrap();
    assert_eq!(got, None);
}

#[test]
fn priority_override_allows_glb_only_when_no_md3_exists() {
    let dir = TempVfsDir::new("glb-only");
    dir.write_pk3(
        "etmain/pak_custom.pk3",
        &[("models/mapobjects/custom/prop.glb", b"solo-glb")],
    );
    let vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();

    let got = vfs
        .read_priority_override(
            "models/mapobjects/custom/prop.glb",
            &[
                "models/mapobjects/custom/prop.md3",
                "models/mapobjects/custom/prop.mdc",
            ],
        )
        .unwrap();
    assert_eq!(got.as_deref(), Some(b"solo-glb".as_slice()));
}

#[test]
fn rekey_server_paks_computes_pure_checksums_without_locking_out_loose_files() {
    let dir = TempVfsDir::new("rekey-server");
    let pak_crc = dir.write_pk3("etmain/pak0.pk3", &[("maps/oasis.bsp", b"oasis-bsp-bytes")]);
    fs::create_dir_all(dir.0.join("etmain/mapscripts")).unwrap();
    fs::write(
        dir.0.join("etmain/mapscripts/oasis.script"),
        b"loose-script",
    )
    .unwrap();
    fs::write(dir.0.join("etmain/shrubbot.cfg"), b"loose-cfg").unwrap();

    let mut vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();
    let before_pure = vfs.paks()[0].pure_checksum;

    // Simulate reading the map BSP before `rekey_server_paks` runs.
    assert_eq!(
        vfs.read_bytes("maps/oasis.bsp").unwrap(),
        b"oasis-bsp-bytes"
    );
    assert_eq!(vfs.referenced_paks(), vec![pak_crc]);

    let feed = 0x1357_2468_i32;
    vfs.rekey_server_paks(feed);

    assert!(
        !vfs.is_pure(),
        "server VFS must never enter client is_pure lockdown"
    );
    let after_pure = vfs.paks()[0].pure_checksum;
    assert_ne!(after_pure, before_pure);

    // Loose server files remain completely readable after rekeying.
    assert_eq!(
        vfs.read_bytes("mapscripts/oasis.script").unwrap(),
        b"loose-script"
    );
    assert_eq!(vfs.read_bytes("shrubbot.cfg").unwrap(), b"loose-cfg");

    // Existing pak read references survive rekeying with updated `pure_checksum`.
    assert_eq!(vfs.referenced_paks(), vec![pak_crc]);
    let ref_infos = vfs.referenced_pak_infos();
    assert_eq!(ref_infos.len(), 1);
    assert_eq!(ref_infos[0].checksum, pak_crc);
    assert_eq!(ref_infos[0].pure_checksum, after_pure);

    // Clearing references resets tracking without changing pure_checksums or pure mode.
    vfs.clear_referenced_paks();
    assert!(!vfs.is_pure());
    assert!(vfs.referenced_paks().is_empty());
    assert!(vfs.referenced_pak_infos().is_empty());
    assert_eq!(vfs.paks()[0].pure_checksum, after_pure);
}

#[test]
fn referenced_pak_infos_tracks_actual_reads_and_ignores_blacklisted_files() {
    let dir = TempVfsDir::new("ref-tracking");
    let stock_crc = dir.write_pk3(
        "etmain/pak0.pk3",
        &[
            ("maps/oasis.bsp", b"oasis"),
            ("scripts/oasis.arena", b"arena"),
        ],
    );
    let multi_map_crc = dir.write_pk3(
        "etmain/multi_assets.pk3",
        &[
            ("maps/bonus.bsp", b"bonus"),
            ("models/custom/crate.md3", b"crate"),
        ],
    );
    let _unread_crc = dir.write_pk3(
        "etmain/unread_map.pk3",
        &[
            ("maps/unused.bsp", b"unused"),
            ("scripts/unused.arena", b"arena"),
        ],
    );

    let vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();

    // Reading blacklisted metadata files does not mark paks as referenced.
    assert_eq!(vfs.read_bytes("scripts/unused.arena").unwrap(), b"arena");
    assert!(vfs.referenced_pak_infos().is_empty());

    // Reading a BSP and a model from a multi-map pack marks both paks as referenced.
    assert_eq!(vfs.read_bytes("maps/oasis.bsp").unwrap(), b"oasis");
    assert_eq!(vfs.read_bytes("models/custom/crate.md3").unwrap(), b"crate");

    let ref_checksums: Vec<i32> = vfs
        .referenced_pak_infos()
        .into_iter()
        .map(|p| p.checksum)
        .collect();
    // Search order in etmain is reverse-lexicographical (`pak0` before `multi_assets`).
    assert_eq!(ref_checksums, vec![stock_crc, multi_map_crc]);
}

#[test]
fn list_dirs_and_get_file_list_strip_prefix_and_support_slash_ext() {
    let dir = TempVfsDir::new("list-dirs");
    dir.write_pk3(
        "etmain/pak0.pk3",
        &[
            ("scripts/cmpgn_centraleurope.campaign", b"cmpgn"),
            ("scripts/oasis.arena", b"arena"),
            ("models/players/temperate/allied/soldier.mdm", b"mdm"),
            ("models/players/hud/head.md3", b"md3"),
            ("models/players/direct_file.md3", b"file"),
            ("autoexec.cfg", b"cfg"),
        ],
    );
    fs::create_dir_all(dir.0.join("etmain/scripts")).unwrap();
    fs::write(dir.0.join("etmain/scripts/custom.campaign"), b"loose").unwrap();
    fs::create_dir_all(dir.0.join("etmain/models/players/arctic")).unwrap();
    fs::create_dir_all(dir.0.join("etmain/dlcache")).unwrap();

    let vfs = Vfs::mount(VfsConfig::new(&dir.0, &dir.0, "etmain")).unwrap();

    // `get_file_list` strips leading `dir/` prefix.
    assert_eq!(
        vfs.get_file_list("scripts", Some(".campaign")).unwrap(),
        vec!["cmpgn_centraleurope.campaign", "custom.campaign"]
    );
    assert_eq!(
        vfs.get_file_list("scripts/", Some("arena")).unwrap(),
        vec!["oasis.arena"]
    );
    // Root directory leaves filenames intact.
    assert_eq!(
        vfs.get_file_list("", Some("cfg")).unwrap(),
        vec!["autoexec.cfg"]
    );

    // `ext == "/"` and `list_dirs` return immediate subdirectories across loose + pk3 layers.
    assert_eq!(
        vfs.get_file_list("models/players", Some("/")).unwrap(),
        vec!["arctic", "hud", "temperate"]
    );
    assert_eq!(
        vfs.list_dirs("models/players/").unwrap(),
        vec!["arctic", "hud", "temperate"]
    );
    // Root listing skips quarantined `dlcache`.
    assert_eq!(vfs.list_dirs("").unwrap(), vec!["models", "scripts"]);
}
