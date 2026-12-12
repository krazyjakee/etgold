use crate::error::VfsError;

use super::pk3::MAX_OPEN_PK3_HANDLES;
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
fn pure_order_keeps_each_matching_layer_once_and_survives_reference_reset() {
    let dir = TempVfsDir::new("pure-duplicates");
    let a = dir.write_pk3("etmain/a.pk3", &[("textures/a.tga", b"shared")]);
    let b = dir.write_pk3("etmain/b.pk3", &[("textures/b.tga", b"other")]);
    let c = dir.write_pk3("etmain/c.pk3", &[("textures/c.tga", b"shared")]);
    assert_eq!(a, c);
    let mut vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();
    vfs.set_pure_server(123, &[b, a, b, c], &[]);
    assert_eq!(vfs.pure_all_pk3_indices, vfs.pure_pk3_indices);
    let paths = vfs.list_files_in_search_order("textures", None).unwrap();
    assert_eq!(
        paths,
        ["textures/b.tga", "textures/c.tga", "textures/a.tga"]
    );

    vfs.read_bytes("textures/c.tga").unwrap();
    assert_eq!(vfs.referenced_paks(), [c]);
    vfs.clear_referenced_paks();
    assert!(vfs.referenced_paks().is_empty());
    assert_eq!(vfs.build_cp_command(1), "cp 1 @ 123");
    assert_eq!(
        vfs.list_files_in_search_order("textures", None).unwrap(),
        paths
    );
    vfs.read_bytes("textures/c.tga").unwrap();
    assert_eq!(vfs.referenced_paks(), [c]);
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

#[test]
fn loose_index_serves_base_from_index_and_home_falls_back_for_runtime_writes() {
    let dir = TempVfsDir::new("loose-index");
    let base = dir.0.join("base");
    let home = dir.0.join("home");
    fs::create_dir_all(base.join("etmain/Textures/Snow")).unwrap();
    fs::write(base.join("etmain/Textures/Snow/Ice.TGA"), b"base-ice").unwrap();
    fs::create_dir_all(home.join("etmain")).unwrap();

    let vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();

    // Base loose file indexed at mount is readable case-insensitively and listed consistently.
    assert!(vfs.exists("textures/snow/ice.tga"));
    assert_eq!(
        vfs.read_bytes("textures/snow/ice.tga").unwrap(),
        b"base-ice"
    );
    assert_eq!(
        vfs.list_files("textures/snow", Some(".tga")).unwrap(),
        vec!["textures/snow/ice.tga"]
    );

    // Non-home base_path misses rely solely on the mount-time index (no live fs::read_dir).
    fs::write(
        base.join("etmain/Textures/Snow/PostMount.TGA"),
        b"late-base",
    )
    .unwrap();
    assert!(!vfs.exists("textures/snow/postmount.tga"));
    assert_eq!(
        vfs.list_files("textures/snow", Some(".tga")).unwrap(),
        vec!["textures/snow/ice.tga"]
    );

    // Home directory falls back to live filesystem lookups for runtime-written `.cfg` / files.
    fs::write(home.join("etmain/runtime.cfg"), b"seta r_gamma 1.5").unwrap();
    fs::create_dir_all(home.join("etmain/Profiles/Player")).unwrap();
    fs::write(
        home.join("etmain/Profiles/Player/EtConfig.CFG"),
        b"seta name Player",
    )
    .unwrap();
    assert!(vfs.exists("runtime.cfg"));
    assert_eq!(vfs.read_string("runtime.cfg").unwrap(), "seta r_gamma 1.5");
    assert!(vfs.exists("profiles/player/etconfig.cfg"));
    assert_eq!(
        vfs.read_string("profiles/player/etconfig.cfg").unwrap(),
        "seta name Player"
    );
}

#[test]
fn rank_tables_and_read_first_by_layer_precedence_match_exact_et_order() {
    let dir = TempVfsDir::new("rank-precedence");
    let base = dir.0.join("base");
    let home = dir.0.join("home");

    let pak0_crc = dir.write_pk3(
        "base/etmain/pak0.pk3",
        &[
            ("textures/wall.tga", b"pak0-tga"),
            ("textures/tie.tga", b"pak0-tie-tga"),
            ("textures/tie.jpg", b"pak0-tie-jpg"),
        ],
    );
    let mod_crc = dir.write_pk3(
        "base/etmain/zzz_mod.pk3",
        &[
            ("textures/wall.jpg", b"mod-jpg"),
            ("textures/only_unpure.tga", b"unpure-only"),
        ],
    );
    fs::create_dir_all(home.join("etmain/textures")).unwrap();
    fs::write(home.join("etmain/textures/loose.jpg"), b"home-loose-jpg").unwrap();
    dir.write_pk3(
        "base/etmain/pak1.pk3",
        &[("textures/loose.tga", b"pak1-tga")],
    );

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();

    // Precomputed O(1) rank tables match exact positions in `ordered_layers`.
    for (rank, &layer) in vfs.ordered_layers.iter().enumerate() {
        match layer {
            LayerIndex::Dir(idx) => assert_eq!(vfs.ordered_dir_ranks[idx], rank),
            LayerIndex::Pk3(idx) => assert_eq!(vfs.ordered_pk3_ranks[idx], rank),
        }
    }

    // Higher-precedence pak's second candidate beats lower-precedence pak's first candidate.
    let (chosen, bytes) = vfs
        .read_first_by_layer_precedence(&["textures/wall.tga", "textures/wall.jpg"])
        .unwrap();
    assert_eq!(chosen, "textures/wall.jpg");
    assert_eq!(bytes, b"mod-jpg");
    assert_eq!(
        vfs.fingerprint_first_by_layer_precedence(&["textures/wall.tga", "textures/wall.jpg"]),
        vfs.file_source_fingerprint("textures/wall.jpg"),
    );
    assert_ne!(
        vfs.fingerprint_first_by_layer_precedence(&["textures/wall.tga", "textures/wall.jpg"]),
        vfs.file_source_fingerprint("textures/wall.tga"),
    );

    // Ties within the same pak break by candidate order.
    let (chosen, bytes) = vfs
        .read_first_by_layer_precedence(&["textures/tie.tga", "textures/tie.jpg"])
        .unwrap();
    assert_eq!(chosen, "textures/tie.tga");
    assert_eq!(bytes, b"pak0-tie-tga");
    assert_eq!(
        vfs.fingerprint_first_by_layer_precedence(&["textures/tie.tga", "textures/tie.jpg"]),
        vfs.file_source_fingerprint("textures/tie.tga"),
    );

    // Higher-precedence loose dir beats lower-precedence pk3.
    let (chosen, bytes) = vfs
        .read_first_by_layer_precedence(&["textures/loose.tga", "textures/loose.jpg"])
        .unwrap();
    assert_eq!(chosen, "textures/loose.jpg");
    assert_eq!(bytes, b"home-loose-jpg");
    assert_eq!(
        vfs.fingerprint_first_by_layer_precedence(&["textures/loose.tga", "textures/loose.jpg"]),
        vfs.file_source_fingerprint("textures/loose.jpg"),
    );

    // Pure server flips precedence to [pak0, zzz_mod]: pak0's .tga now wins over zzz_mod's .jpg.
    vfs.set_pure_server_with_referenced(
        99,
        &[pak0_crc, mod_crc],
        &["etmain/pak0".to_owned(), "etmain/zzz_mod".to_owned()],
        &[],
        None,
    );
    for (rank, &pk3_idx) in vfs.pure_pk3_indices.iter().enumerate() {
        assert_eq!(vfs.pure_pk3_ranks[pk3_idx], rank);
    }
    let (chosen, bytes) = vfs
        .read_first_by_layer_precedence(&["textures/wall.jpg", "textures/wall.tga"])
        .unwrap();
    assert_eq!(chosen, "textures/wall.tga");
    assert_eq!(bytes, b"pak0-tga");
    assert_eq!(
        vfs.fingerprint_first_by_layer_precedence(&["textures/wall.jpg", "textures/wall.tga"]),
        vfs.file_source_fingerprint("textures/wall.tga"),
    );

    // Unpure pk3_index rebuild is skipped while `is_pure == true` and lazily rebuilt on clear.
    assert!(vfs.pk3_index.is_empty());
    assert!(vfs.pk3_index_dirty);

    // Pure server with only pak0 reports PureViolation for asset in unpure zzz_mod.
    vfs.set_pure_server(99, &[pak0_crc], &["etmain/pak0".to_owned()]);
    assert!(matches!(
        vfs.read_first_by_layer_precedence(&["textures/only_unpure.tga", "textures/missing.jpg"]),
        Err(VfsError::PureViolation(_))
    ));
    assert!(matches!(
        vfs.read_first_by_layer_precedence(&["textures/nope.tga", "textures/nope.jpg"]),
        Err(VfsError::NotFound(_))
    ));

    // Leaving pure mode lazily rebuilds `pk3_index`.
    vfs.clear_pure_server();
    assert!(!vfs.pk3_index_dirty);
    assert_eq!(
        vfs.read_bytes("textures/only_unpure.tga").unwrap(),
        b"unpure-only"
    );
}

#[test]
fn pk3_entry_paths_are_interned_across_layers_and_overlay_indices() {
    let dir = TempVfsDir::new("arc-intern");
    let shared = "textures/common/caulk.tga";
    let pak0_crc = dir.write_pk3("etmain/pak0.pk3", &[(shared, b"stock")]);
    let pak1_crc = dir.write_pk3("etmain/pak1.pk3", &[(shared, b"override")]);

    let mut vfs = Vfs::mount(VfsConfig::new(&dir.0, "", "etmain")).unwrap();
    let k0 = vfs.pk3_layers[0].entries.get_key_value(shared).unwrap().0;
    let k1 = vfs.pk3_layers[1].entries.get_key_value(shared).unwrap().0;
    let k_idx = vfs.pk3_index.get_key_value(shared).unwrap().0;
    let k_all = vfs.all_pk3_paths.get(shared).unwrap();
    assert!(Arc::ptr_eq(k0, k1));
    assert!(Arc::ptr_eq(k0, k_idx));
    assert!(Arc::ptr_eq(k0, k_all));

    vfs.set_pure_server(
        7,
        &[pak1_crc, pak0_crc],
        &["etmain/pak1".to_owned(), "etmain/pak0".to_owned()],
    );
    let k_pure = vfs.pure_pk3_index.get_key_value(shared).unwrap().0;
    assert!(Arc::ptr_eq(
        vfs.pk3_layers[0].entries.get_key_value(shared).unwrap().0,
        k_pure
    ));
}

#[test]
fn dlcache_paks_stay_closed_at_mount_and_respect_lru_fd_cap() {
    let dir = TempVfsDir::new("dlcache-lru");
    let base = dir.0.join("base");
    let home = dir.0.join("home");

    dir.write_pk3("base/etmain/pak0.pk3", &[("maps/oasis.bsp", b"oasis")]);
    let dlcache_count = MAX_OPEN_PK3_HANDLES + 8;
    for i in 0..dlcache_count {
        let rel = format!("home/etmain/dlcache/map_{i:03}.pk3");
        let entry = format!("maps/dlmap_{i:03}.bsp");
        let payload = format!("payload-{i:03}");
        dir.write_pk3(&rel, &[(&entry, payload.as_bytes())]);
    }

    let mut vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();

    // Only the 1 non-quarantined base pak holds an open handle; all quarantined dlcache paks
    // dropped their OS file handles after central-directory indexing.
    assert_eq!(vfs.archive_pool.open_count(), 1);

    // Lazily reading every quarantined dlcache pak succeeds and never exceeds MAX_OPEN_PK3_HANDLES.
    for i in 0..dlcache_count {
        let entry = format!("maps/dlmap_{i:03}.bsp");
        let expected = format!("payload-{i:03}");
        assert_eq!(
            vfs.read_discoverable_bytes(&entry).unwrap(),
            expected.as_bytes()
        );
        assert!(vfs.archive_pool.open_count() <= MAX_OPEN_PK3_HANDLES);
    }
    assert_eq!(vfs.archive_pool.open_count(), MAX_OPEN_PK3_HANDLES);

    // Activating one dlcache map then clearing scope evicts inactive quarantined handles.
    vfs.set_local_map_scope(Some("dlmap_000"));
    assert_eq!(
        vfs.read_bytes("maps/dlmap_000.bsp").unwrap(),
        b"payload-000"
    );
    let dl0_id = vfs
        .pk3_layers
        .iter()
        .find(|p| p.info.name == "map_000")
        .unwrap()
        .id;
    assert!(vfs.archive_pool.contains(dl0_id));

    vfs.clear_pure_server();
    assert!(!vfs.archive_pool.contains(dl0_id));
}

#[test]
fn positional_file_reader_supports_independent_concurrent_clones() {
    use std::io::{Read, Seek, SeekFrom};

    let dir = TempVfsDir::new("positional-reader");
    let path = dir.0.join("payload.bin");
    // 40 KiB (> POSITIONAL_READ_BUF_SIZE) with deterministic byte pattern.
    let payload: Vec<u8> = (0..40_960usize)
        .map(|i| ((i.wrapping_mul(31) ^ (i >> 5)) & 0xff) as u8)
        .collect();
    fs::write(&path, &payload).unwrap();

    let base_reader = pk3::PositionalFileReader::open(&path).unwrap();

    // Negative / underflow seeks fail cleanly with InvalidInput.
    let mut err_reader = base_reader.clone();
    assert_eq!(
        err_reader.seek(SeekFrom::Current(-1)).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
    assert_eq!(
        err_reader
            .seek(SeekFrom::End(-(payload.len() as i64) - 1))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidInput
    );

    // 8 independent clones share one OS FD while seeking and reading small + large ranges.
    let expected = &payload;
    let template = &base_reader;
    std::thread::scope(|scope| {
        for worker in 0..8usize {
            scope.spawn(move || {
                let mut r = template.clone();
                // Large unbuffered read (>= 8 KiB) from worker-dependent offset.
                let large_off = worker * 1337;
                let large_len = 10_000;
                let pos = r.seek(SeekFrom::Start(large_off as u64)).unwrap();
                assert_eq!(pos, large_off as u64);
                let mut large_buf = vec![0u8; large_len];
                r.read_exact(&mut large_buf).unwrap();
                assert_eq!(large_buf, expected[large_off..large_off + large_len]);

                // Backwards seek from End + small buffered reads (< 8 KiB).
                let tail_len = 257 + worker * 19;
                let tail_off = expected.len() - tail_len;
                let pos = r.seek(SeekFrom::End(-(tail_len as i64))).unwrap();
                assert_eq!(pos, tail_off as u64);
                let mut tail_buf = vec![0u8; tail_len];
                r.read_exact(&mut tail_buf).unwrap();
                assert_eq!(tail_buf, expected[tail_off..]);

                // Small forward + backward relative seeks inside the 8 KiB read-ahead window.
                r.seek(SeekFrom::Start(128)).unwrap();
                let mut a = [0u8; 64];
                r.read_exact(&mut a).unwrap();
                assert_eq!(a, expected[128..192]);
                r.seek(SeekFrom::Current(-32)).unwrap();
                let mut b = [0u8; 64];
                r.read_exact(&mut b).unwrap();
                assert_eq!(b, expected[160..224]);
            });
        }
    });
}

#[test]
fn parallel_pk3_reads_share_single_fd_without_serializing_and_preserve_dlcache_cap() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let dir = TempVfsDir::new("parallel-pk3");
    let base = dir.0.join("base");
    let home = dir.0.join("home");
    let pk3_path = base.join("etmain/pak0.pk3");
    fs::create_dir_all(pk3_path.parent().unwrap()).unwrap();
    fs::create_dir_all(home.join("etmain/dlcache")).unwrap();

    // Build a deflated `.pk3` with 24 entries of varying sizes (both < and > 8 KiB).
    let entry_count = 24usize;
    let mut expected: Vec<(String, Vec<u8>)> = Vec::with_capacity(entry_count);
    {
        let file = fs::File::create(&pk3_path).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..entry_count {
            let name = format!("textures/test/entry_{i:02}.bin");
            let size = 1024 + i * 768;
            let data: Vec<u8> = (0..size)
                .map(|j| ((i * 53 + j * 17) & 0xff) as u8)
                .collect();
            writer.start_file(&name, opts).unwrap();
            writer.write_all(&data).unwrap();
            expected.push((name, data));
        }
        writer.finish().unwrap();
    }
    // Also place a quarantined dlcache pak to verify lazy open remains closed at mount.
    dir.write_pk3(
        "home/etmain/dlcache/lazy_parallel.pk3",
        &[("maps/lazy_parallel.bsp", b"lazy-bsp-payload")],
    );

    let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());
    assert_eq!(vfs.archive_pool.open_count(), 1);

    // 8 threads concurrently inflate all 24 entries in staggered orders from the same `.pk3`.
    let expected_ref = &expected;
    std::thread::scope(|scope| {
        for worker in 0..8usize {
            let vfs = Arc::clone(&vfs);
            scope.spawn(move || {
                for round in 0..3usize {
                    for step in 0..entry_count {
                        let idx = (step * 5 + worker * 3 + round) % entry_count;
                        let (name, want) = &expected_ref[idx];
                        let got = vfs.read_bytes(name).unwrap();
                        assert_eq!(&got, want);
                    }
                }
            });
        }
    });

    // All concurrent readers shared the single pooled OS FD for `pak0.pk3`.
    assert_eq!(vfs.archive_pool.open_count(), 1);

    // Concurrent lazy reads of the quarantined dlcache pak succeed and open at most 1 extra FD.
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let vfs = Arc::clone(&vfs);
            scope.spawn(move || {
                let got = vfs.read_discoverable_bytes("maps/lazy_parallel.bsp");
                assert_eq!(got.unwrap(), b"lazy-bsp-payload");
            });
        }
    });
    assert_eq!(vfs.archive_pool.open_count(), 2);
}

#[test]
fn rescoped_shares_arc_layers_isolates_pure_state_and_tracks_signatures() {
    let dir = TempVfsDir::new("rescoped-layers");
    let base = dir.0.join("base");
    let home = dir.0.join("home");
    fs::create_dir_all(base.join("etmain")).unwrap();
    fs::create_dir_all(home.join("etmain/dlcache")).unwrap();
    fs::write(base.join("etmain/loose.txt"), b"loose").unwrap();

    let pak0_crc = dir.write_pk3(
        "base/etmain/pak0.pk3",
        &[
            ("maps/oasis.bsp", b"oasis-bsp"),
            ("maps/goldrush.bsp", b"goldrush-bsp"),
            ("scripts/common.shader", b"common/caulk { }\n"),
            ("textures/stock.tga", b"stock"),
        ],
    );
    let custom_a_crc = dir.write_pk3(
        "base/etmain/custom_a.pk3",
        &[
            ("maps/custom_a.bsp", b"custom-a-bsp"),
            ("scripts/custom_a.shader", b"custom_a/wall { }\n"),
            ("textures/a.tga", b"a"),
        ],
    );
    let _custom_b_crc = dir.write_pk3(
        "base/etmain/custom_b.pk3",
        &[
            ("maps/custom_b.bsp", b"custom-b-bsp"),
            ("textures/b.tga", b"b"),
        ],
    );

    let cfg = VfsConfig::new(&base, &home, "etmain");
    let vfs = Vfs::mount(cfg.clone()).unwrap();
    assert!(vfs.can_rescope_for(&cfg, &[]));
    assert!(!vfs.can_rescope_for(&VfsConfig::new(&base, &home, "legacy"), &[]));

    // Rescoped views share every Arc layer, path set, and archive handle pool.
    let mut oasis = vfs.rescoped();
    oasis.set_local_map_scope(Some("oasis"));
    let mut goldrush = vfs.rescoped();
    goldrush.set_local_map_scope(Some("goldrush"));
    let mut scoped_a = vfs.rescoped();
    scoped_a.set_local_map_scope(Some("custom_a"));
    let mut scoped_b = vfs.rescoped();
    scoped_b.set_local_map_scope(Some("custom_b"));

    assert_eq!(vfs.pk3_layers.len(), oasis.pk3_layers.len());
    for (orig, copy) in vfs.pk3_layers.iter().zip(&oasis.pk3_layers) {
        assert!(Arc::ptr_eq(orig, copy));
    }
    assert_eq!(vfs.dir_layers.len(), oasis.dir_layers.len());
    for (orig, copy) in vfs.dir_layers.iter().zip(&oasis.dir_layers) {
        assert!(Arc::ptr_eq(orig, copy));
    }
    assert!(Arc::ptr_eq(&vfs.archive_pool, &oasis.archive_pool));
    assert!(Arc::ptr_eq(&vfs.all_pk3_paths, &oasis.all_pk3_paths));

    // Scope isolation works without mutating the original Vfs.
    assert!(scoped_a.exists("maps/custom_a.bsp"));
    assert!(!scoped_a.exists("maps/custom_b.bsp"));
    assert!(scoped_b.exists("maps/custom_b.bsp"));
    assert!(!scoped_b.exists("maps/custom_a.bsp"));

    // Stock-only map switches keep identical active-layer and shader-pak signatures.
    assert_eq!(
        oasis.active_layer_signature(),
        goldrush.active_layer_signature()
    );
    assert_eq!(
        oasis.shader_pak_signature(),
        goldrush.shader_pak_signature()
    );

    // Activating custom_b (no scripts/*.shader) changes active_layer_signature, NOT shader sig.
    assert_ne!(
        oasis.active_layer_signature(),
        scoped_b.active_layer_signature()
    );
    assert_eq!(
        oasis.shader_pak_signature(),
        scoped_b.shader_pak_signature()
    );

    // Activating custom_a (has scripts/custom_a.shader) changes BOTH signatures.
    assert_ne!(
        oasis.shader_pak_signature(),
        scoped_a.shader_pak_signature()
    );

    // Pure checksums and referenced_paks are isolated per Vfs instance.
    let mut pure_view = vfs.rescoped();
    pure_view.set_pure_server_with_referenced(
        98_765,
        &[pak0_crc, custom_a_crc],
        &[],
        &[pak0_crc],
        Some("oasis"),
    );
    let stock = pure_view.read_bytes("textures/stock.tga").unwrap();
    assert_eq!(stock, b"stock");
    assert_eq!(pure_view.referenced_paks(), vec![pak0_crc]);
    assert!(vfs.referenced_paks().is_empty());
    let orig_pure_crc = vfs
        .paks()
        .into_iter()
        .find(|p| p.checksum == pak0_crc)
        .unwrap()
        .pure_checksum;
    let keyed_pure_crc = pure_view
        .paks()
        .into_iter()
        .find(|p| p.checksum == pak0_crc)
        .unwrap()
        .pure_checksum;
    assert_ne!(orig_pure_crc, keyed_pure_crc);

    // Adding a newly downloaded `.pk3` invalidates `can_rescope_for`.
    dir.write_pk3(
        "home/etmain/dlcache/downloaded_map.pk3",
        &[("maps/downloaded.bsp", b"dl")],
    );
    assert!(!vfs.can_rescope_for(&cfg, &[]));
}
