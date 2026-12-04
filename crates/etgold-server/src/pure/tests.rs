use super::*;
use etgold_vfs::PureState;

#[test]
fn verify_cp_command_matches_vfs_pure_state_builder() {
    let feed = 0x1234_5678_i32;
    let paks = vec![
        PakInfo {
            name: "pak0".to_owned(),
            game_dir: "etmain".to_owned(),
            path: PathBuf::from("/et/etmain/pak0.pk3"),
            checksum: 100,
            pure_checksum: 1001,
            entry_count: 10,
        },
        PakInfo {
            name: "legacy_v2.83".to_owned(),
            game_dir: "legacy".to_owned(),
            path: PathBuf::from("/et/legacy/legacy_v2.83.pk3"),
            checksum: 200,
            pure_checksum: 2002,
            entry_count: 20,
        },
    ];
    let manifest = PureManifest::from_paks(feed, paks.clone(), paks);

    let mut client_pure = PureState::new();
    client_pure.set_pure_server(
        feed as u32,
        &[100, 200],
        &["pak0".into(), "legacy_v2.83".into()],
    );
    client_pure.record_referenced_pak(100, 1001);
    client_pure.record_referenced_pak(200, 2002);

    let cp = client_pure.build_cp_command_with_modules(77, Some(2002), Some(2002));
    assert_eq!(manifest.verify_cp_command(&cp, 77), PureVerifyResult::Valid);
    assert_eq!(
        manifest.verify_cp_command(&cp, 88),
        PureVerifyResult::StaleServerId {
            got: 77,
            expected: 88
        }
    );

    // Tampered digest fails verification.
    let bad_cp = "cp 77 2002 2002 @ 1001 2002 999999";
    assert!(matches!(
        manifest.verify_cp_command(bad_cp, 77),
        PureVerifyResult::Invalid(_)
    ));

    // Unknown pak checksum fails verification.
    let bad_pak_digest = feed ^ 5555 ^ 1;
    let bad_pak_cp = format!("cp 77 @ 5555 {bad_pak_digest}");
    assert!(matches!(
        manifest.verify_cp_command(&bad_pak_cp, 77),
        PureVerifyResult::Invalid(_)
    ));
}

#[test]
fn download_path_validation_blocks_traversal_and_stock_paks() {
    let paks = vec![
        PakInfo {
            name: "pak0".to_owned(),
            game_dir: "etmain".to_owned(),
            path: PathBuf::from("/et/etmain/pak0.pk3"),
            checksum: 1,
            pure_checksum: 11,
            entry_count: 1,
        },
        PakInfo {
            name: "custom_map".to_owned(),
            game_dir: "etmain".to_owned(),
            path: PathBuf::from("/et/etmain/custom_map.pk3"),
            checksum: 2,
            pure_checksum: 22,
            entry_count: 1,
        },
    ];
    let manifest = PureManifest::from_paks(42, paks.clone(), paks);

    assert!(
        manifest
            .resolve_downloadable_pak("etmain/pak0.pk3")
            .is_none()
    );
    assert!(
        manifest
            .resolve_downloadable_pak("../etmain/custom_map.pk3")
            .is_none()
    );
    assert!(
        manifest
            .resolve_downloadable_pak("etmain/server.cfg")
            .is_none()
    );
    assert!(manifest.resolve_downloadable_pak("/etc/passwd").is_none());
    assert_eq!(
        manifest
            .resolve_downloadable_pak("etmain/custom_map.pk3")
            .map(|p| p.name.as_str()),
        Some("custom_map")
    );
}

fn write_stored_pk3(path: &Path, entries: &[(&str, &[u8])]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, data) in entries {
        let offset = out.len() as u32;
        let crc = etgold_vfs::crc32_bytes(data);
        let size = data.len() as u32;
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;

        out.extend_from_slice(&0x0403_4B50_u32.to_le_bytes());
        out.extend_from_slice(&20_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4B50_u32.to_le_bytes());
        cd.extend_from_slice(&20_u16.to_le_bytes());
        cd.extend_from_slice(&20_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&size.to_le_bytes());
        cd.extend_from_slice(&name_len.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u16.to_le_bytes());
        cd.extend_from_slice(&0_u32.to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4B50_u32.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    std::fs::write(path, out).unwrap();
}

#[test]
fn from_vfs_keeps_server_loose_files_readable_and_refreshes_referenced_paks() {
    let dir = std::env::temp_dir().join(format!(
        "etgold-server-pure-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    write_stored_pk3(
        &dir.join("etmain/pak0.pk3"),
        &[("maps/oasis.bsp", b"oasis-bsp")],
    );
    write_stored_pk3(
        &dir.join("etmain/shared_maps.pk3"),
        &[
            ("maps/other_map.bsp", b"other-bsp"),
            ("models/shared/crate.md3", b"crate-md3"),
        ],
    );
    write_stored_pk3(
        &dir.join("etmain/unused_map.pk3"),
        &[("maps/unused.bsp", b"unused-bsp")],
    );
    std::fs::create_dir_all(dir.join("etmain/mapscripts")).unwrap();
    std::fs::write(dir.join("etmain/mapscripts/oasis.script"), b"loose-script").unwrap();
    std::fs::write(dir.join("etmain/maps_loose.lua"), b"loose-lua").unwrap();

    let mut vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&dir, "", "etmain")).unwrap();

    let feed = 0x55AA_1234_i32;
    let mut manifest = PureManifest::from_vfs(&mut vfs, feed, Some("oasis"));

    // Server VFS must NOT be put in client-side `is_pure` lockdown.
    assert!(!vfs.is_pure());
    assert_eq!(manifest.paks.len(), 3);
    // No pak assets have been read yet -> graceful empty referenced list.
    assert!(manifest.referenced_paks.is_empty());
    assert_eq!(manifest.sv_referenced_paks_string(), "");

    // Loose server files remain readable.
    assert_eq!(
        vfs.read_bytes("mapscripts/oasis.script").unwrap(),
        b"loose-script"
    );
    assert_eq!(vfs.read_bytes("maps_loose.lua").unwrap(), b"loose-lua");

    // Map load + GAME_INIT read from stock pak0 and a multi-map asset pack.
    assert_eq!(vfs.read_bytes("maps/oasis.bsp").unwrap(), b"oasis-bsp");
    assert_eq!(
        vfs.read_bytes("models/shared/crate.md3").unwrap(),
        b"crate-md3"
    );

    manifest.refresh_referenced_from_vfs(&vfs);
    let ref_names: Vec<&str> = manifest
        .referenced_paks
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(ref_names, vec!["shared_maps", "pak0"]);
    assert_eq!(
        manifest.sv_referenced_pak_names_string(),
        "etmain/shared_maps etmain/pak0"
    );

    // `verify_cp_command` accepts client `cp` built with the rekeyed `pure_checksum`s.
    let p0 = manifest.referenced_paks[0].pure_checksum;
    let p1 = manifest.referenced_paks[1].pure_checksum;
    let digest = feed ^ p0 ^ p1 ^ 2;
    let cp = format!("cp 42 @ {p0} {p1} {digest}");
    assert_eq!(manifest.verify_cp_command(&cp, 42), PureVerifyResult::Valid);

    // Empty attested pak list (`cp <id> @ <feed>`) must be rejected.
    let empty_cp = format!("cp 42 @ {feed}");
    assert!(matches!(
        manifest.verify_cp_command(&empty_cp, 42),
        PureVerifyResult::Invalid(_)
    ));

    // Omitting a required active referenced pak must be rejected.
    let partial_digest = feed ^ p0 ^ 1;
    let partial_cp = format!("cp 42 @ {p0} {partial_digest}");
    assert!(matches!(
        manifest.verify_cp_command(&partial_cp, 42),
        PureVerifyResult::Invalid(_)
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

fn temp_pk3_manifest(tag: &str, payload: &[u8]) -> (PathBuf, PureManifest) {
    let dir = std::env::temp_dir().join(format!(
        "etgold-server-dl-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pk3_path = dir.join("etmain/custom_map.pk3");
    std::fs::create_dir_all(pk3_path.parent().unwrap()).unwrap();
    std::fs::write(&pk3_path, payload).unwrap();
    let pak = PakInfo {
        name: "custom_map".to_owned(),
        game_dir: "etmain".to_owned(),
        path: pk3_path,
        checksum: 1234,
        pure_checksum: 5678,
        entry_count: 1,
    };
    let manifest = PureManifest::from_paks(99, vec![pak.clone()], vec![pak]);
    (dir, manifest)
}

#[test]
fn udp_download_always_emits_trailing_zero_byte_eof_block() {
    // Non-multiple of MAX_DOWNLOAD_BLOCK_SIZE (1024 + 300 = 1324 bytes).
    let payload = vec![0xABu8; MAX_DOWNLOAD_BLOCK_SIZE + 300];
    let (dir, manifest) = temp_pk3_manifest("eof", &payload);

    let mut dl = ClientDownload::begin(
        "etmain/custom_map.pk3",
        &manifest,
        true,
        false,
        "",
        false,
        "",
        false,
    );
    let t0 = Instant::now();

    let Some(DownloadMessage::Block(b0)) = dl.next_message_at(t0) else {
        panic!("expected block 0");
    };
    assert_eq!(b0.block, 0);
    assert_eq!(b0.total_size, Some(payload.len() as i32));
    assert_eq!(b0.data.len(), MAX_DOWNLOAD_BLOCK_SIZE);

    let Some(DownloadMessage::Block(b1)) = dl.next_message_at(t0) else {
        panic!("expected block 1");
    };
    assert_eq!(b1.block, 1);
    assert_eq!(b1.total_size, None);
    assert_eq!(b1.data.len(), 300);

    // Mandatory trailing 0-byte EOF block MUST be emitted even though block 1 < 1024 bytes.
    let Some(DownloadMessage::Block(b2)) = dl.next_message_at(t0) else {
        panic!("expected 0-byte EOF block 2");
    };
    assert_eq!(b2.block, 2);
    assert_eq!(b2.total_size, None);
    assert!(b2.data.is_empty());

    dl.ack_block(0);
    dl.ack_block(1);
    dl.ack_block(2);
    assert!(dl.is_udp_complete());
    // No spurious retransmit after EOF is acknowledged.
    assert!(
        dl.next_message_at(t0 + UDP_DOWNLOAD_RETRANSMIT_TIMEOUT * 2)
            .is_none()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn udp_download_sliding_window_and_retransmit_on_duplicate_ack_or_timeout() {
    let payload = vec![0xCDu8; MAX_DOWNLOAD_BLOCK_SIZE * (MAX_DOWNLOAD_WINDOW + 2)];
    let (dir, manifest) = temp_pk3_manifest("window", &payload);

    let mut dl = ClientDownload::begin(
        "etmain/custom_map.pk3",
        &manifest,
        true,
        false,
        "",
        false,
        "",
        false,
    );
    let t0 = Instant::now();

    assert!(dl.is_udp_streaming());
    // Up to MAX_DOWNLOAD_WINDOW (48) blocks can be transmitted without acks.
    for expected in 0..MAX_DOWNLOAD_WINDOW {
        let Some(DownloadMessage::Block(blk)) = dl.next_message_at(t0) else {
            panic!("expected block {expected}");
        };
        assert_eq!(blk.block, expected as u16);
    }
    // Window is now full -> returns None before timeout.
    assert!(dl.next_message_at(t0).is_none());

    // Timeout retransmits from block 0.
    let t1 = t0 + UDP_DOWNLOAD_RETRANSMIT_TIMEOUT;
    let Some(DownloadMessage::Block(re_b0)) = dl.next_message_at(t1) else {
        panic!("expected timeout retransmit of block 0");
    };
    assert_eq!(re_b0.block, 0);

    // Advance past blocks 0 and 1, then send duplicate `nextdl 0` -> immediately rewinds to 1.
    let Some(DownloadMessage::Block(re_b1)) = dl.next_message_at(t1) else {
        panic!("expected block 1");
    };
    assert_eq!(re_b1.block, 1);
    dl.ack_block(0);
    dl.ack_block(0);
    let Some(DownloadMessage::Block(dup_b1)) = dl.next_message_at(t1) else {
        panic!("expected immediate retransmit of block 1 on duplicate nextdl");
    };
    assert_eq!(dup_b1.block, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn download_rate_limiter_paces_sv_dl_rate_without_idle_bursts() {
    let t0 = Instant::now();
    let mut limiter = DownloadRateLimiter::default();
    // First refill only starts the clock.
    limiter.refill(t0, 100);
    assert!(!limiter.has_allowance());

    // 100 KB/s for one 50 ms frame (`sv_fps 20`) = 5120 bytes = five 1 KiB blocks.
    limiter.refill(t0 + Duration::from_millis(50), 100);
    let mut sent = 0;
    while limiter.has_allowance() {
        limiter.spend(MAX_DOWNLOAD_BLOCK_SIZE);
        sent += 1;
    }
    assert_eq!(sent, 5);

    // A long idle stretch only carries MAX_CARRY (100 ms = 10 blocks) forward.
    limiter.refill(t0 + Duration::from_secs(10), 100);
    let mut sent = 0;
    while limiter.has_allowance() {
        limiter.spend(MAX_DOWNLOAD_BLOCK_SIZE);
        sent += 1;
    }
    assert_eq!(sent, 10);

    // `sv_dlRate 0` is unlimited.
    limiter.refill(t0 + Duration::from_secs(11), 0);
    limiter.spend(usize::MAX);
    assert!(limiter.has_allowance());
}

#[test]
fn www_redirect_uses_base_url_first_blocks_nextdl_bypass_and_handles_wwwdl() {
    let payload = vec![0xEEu8; 2048];
    let (dir, manifest) = temp_pk3_manifest("www", &payload);
    let t0 = Instant::now();

    // Capable client gets sv_wwwBaseURL/<file> first (NOT sv_wwwFallbackURL!).
    let mut dl = ClientDownload::begin(
        "etmain/custom_map.pk3",
        &manifest,
        true,
        true,
        "https://dl.example.com/et/",
        true,
        "https://example.com/fallback",
        true,
    );
    assert!(!dl.is_udp_streaming());
    let Some(DownloadMessage::WwwRedirect { url, size, flags }) = dl.next_message_at(t0) else {
        panic!("expected initial WwwRedirect");
    };
    assert_eq!(url, "https://dl.example.com/et/etmain/custom_map.pk3");
    assert_eq!(size, 2048);
    assert_eq!(flags, DL_FLAG_DISCON);
    assert_eq!(flags & DL_FLAG_URL, 0);

    // Sending `nextdl 0` must NOT bypass WwwPending and trigger UDP blocks.
    dl.ack_block(0);
    assert!(dl.next_message_at(t0).is_none());

    assert_eq!(dl.handle_wwwdl("ack", true), WwwdlAction::Continue);
    // `wwwdl fail` falls back to sv_wwwFallbackURL + DL_FLAG_URL.
    assert_eq!(dl.handle_wwwdl("fail", true), WwwdlAction::Continue);
    let Some(DownloadMessage::WwwRedirect { url, flags, .. }) = dl.next_message_at(t0) else {
        panic!("expected fallback WwwRedirect");
    };
    assert_eq!(url, "https://example.com/fallback");
    assert_eq!(flags, DL_FLAG_DISCON | DL_FLAG_URL);

    // Non-WWW-capable client gets sv_wwwFallbackURL + DL_FLAG_URL directly.
    let mut non_www = ClientDownload::begin(
        "etmain/custom_map.pk3",
        &manifest,
        true,
        true,
        "https://dl.example.com/et",
        false,
        "https://example.com/fallback",
        false,
    );
    let Some(DownloadMessage::WwwRedirect { url, flags, .. }) = non_www.next_message_at(t0) else {
        panic!("expected fallback redirect for !client_www_capable");
    };
    assert_eq!(url, "https://example.com/fallback");
    assert_eq!(flags, DL_FLAG_URL);

    assert_eq!(
        non_www.handle_wwwdl("done", true),
        WwwdlAction::ClearDownload
    );
    assert!(matches!(
        non_www.handle_wwwdl("bbl8r", true),
        WwwdlAction::Disconnect(_)
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn udp_download_keeps_persistent_file_handle_across_sequential_reads_and_rewind() {
    let total = MAX_DOWNLOAD_BLOCK_SIZE * 4 + 123;
    let payload: Vec<u8> = (0..total).map(|i| ((i * 29 + 7) & 0xff) as u8).collect();
    let (dir, manifest) = temp_pk3_manifest("persistent_fd", &payload);

    // HTTP redirect does not open a file descriptor until UDP fallback is entered.
    let mut www_dl = ClientDownload::begin(
        "etmain/custom_map.pk3",
        &manifest,
        true,
        true,
        "https://dl.example.com/et",
        false,
        "",
        true,
    );
    assert!(!www_dl.has_open_file());
    assert_eq!(www_dl.handle_wwwdl("fail", true), WwwdlAction::Continue);
    assert!(www_dl.has_open_file());
    drop(www_dl);

    // Direct UDP download opens the file once at start.
    let mut dl = ClientDownload::begin(
        "etmain/custom_map.pk3",
        &manifest,
        true,
        false,
        "",
        false,
        "",
        false,
    );
    assert!(dl.has_open_file());

    // On Unix, unlinking the path proves subsequent blocks and rewinds never call `File::open`.
    #[cfg(unix)]
    std::fs::remove_file(&dl.file_path).expect("unlink while handle open");

    let t0 = Instant::now();

    // Stream blocks 0..=2 sequentially (zero seeks).
    for blk_idx in 0..3u16 {
        let Some(DownloadMessage::Block(b)) = dl.next_message_at(t0) else {
            panic!("expected block {blk_idx}");
        };
        let start = usize::from(blk_idx) * MAX_DOWNLOAD_BLOCK_SIZE;
        assert_eq!(b.block, blk_idx);
        assert_eq!(b.data, &payload[start..start + MAX_DOWNLOAD_BLOCK_SIZE]);
    }

    // Duplicate `nextdl 0` rewinds to block 1 (seeks backward on the same open handle).
    dl.ack_block(0);
    dl.ack_block(0);
    let Some(DownloadMessage::Block(rewound)) = dl.next_message_at(t0) else {
        panic!("expected rewound block 1");
    };
    assert_eq!(rewound.block, 1);
    assert_eq!(
        rewound.data,
        &payload[MAX_DOWNLOAD_BLOCK_SIZE..MAX_DOWNLOAD_BLOCK_SIZE * 2]
    );

    // Stream remaining blocks 2..=4 plus 0-byte EOF block 5.
    for blk_idx in 2..=5u16 {
        let Some(DownloadMessage::Block(b)) = dl.next_message_at(t0) else {
            panic!("expected block {blk_idx}");
        };
        assert_eq!(b.block, blk_idx);
        let start = usize::from(blk_idx) * MAX_DOWNLOAD_BLOCK_SIZE;
        if start >= payload.len() {
            assert!(b.data.is_empty());
        } else {
            let end = (start + MAX_DOWNLOAD_BLOCK_SIZE).min(payload.len());
            assert_eq!(b.data, &payload[start..end]);
        }
        dl.ack_block(blk_idx);
    }

    assert!(dl.is_udp_complete());
    assert!(!dl.has_open_file(), "FD must be released upon EOF ack");

    let _ = std::fs::remove_dir_all(&dir);
}
