use super::mirror::*;

use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use etgold_cvar::CvarRegistry;
use etgold_net::DownloadBlock;
use etgold_vfs::{DEFAULT_MIRROR_URLS, MirrorEntry, MirrorIndex, parse_mirror_urls};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::*;

const NO_HISTORY: &DownloadHistory = &DownloadHistory {
    mounted: Vec::new(),
    unmounted: Vec::new(),
};

fn refs() -> Vec<(i32, String)> {
    let info = InfoString::parse(
        r"\sv_referencedPaks\111 222 -333 \sv_referencedPakNames\etmain/pak0 etmain/goldrush_te legacy/legacy_v2.83",
    );
    referenced_paks(&info)
}

/// Isolated temporary `fs_homepath` for one test.
fn temp_home(label: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!("etgold-dl-test-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    home
}

fn pk3_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(name, data) in files {
            writer.start_file(name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

fn pk3_checksum(bytes: &[u8], dir: &Path) -> i32 {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("probe.pk3");
    std::fs::write(&path, bytes).unwrap();
    let sum = etgold_vfs::pk3_file_checksum(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    sum
}

fn block(block: u16, total_size: Option<i32>, data: &[u8]) -> DownloadMessage {
    DownloadMessage::Block(DownloadBlock {
        block,
        total_size,
        data: data.to_vec(),
    })
}

#[test]
fn referenced_paks_pair_checksums_with_names() {
    assert_eq!(
        refs(),
        vec![
            (111, "etmain/pak0".to_owned()),
            (222, "etmain/goldrush_te".to_owned()),
            (-333, "legacy/legacy_v2.83".to_owned()),
        ]
    );
}

#[test]
fn missing_downloads_skip_id_paks_and_mounted_checksums() {
    let have: HashSet<i32> = [222].into();
    let missing = missing_downloads(&refs(), &have, "legacy", |_| false, NO_HISTORY).unwrap();
    assert_eq!(
        missing,
        vec![PendingDownload {
            remote: "legacy/legacy_v2.83.pk3".to_owned(),
            local: "legacy/dlcache/legacy_v2.83.pk3".to_owned(),
            checksum: -333,
        }]
    );
    assert_eq!(
        missing_pak_names(&refs(), &have),
        vec!["legacy/legacy_v2.83"]
    );
}

#[test]
fn id_paks_cover_pak0_to_pak2_and_mp_bin_only() {
    for stock in [
        "etmain/pak0",
        "etmain/PAK2",
        "etmain/mp_bin",
        "ETMAIN/MP_BIN",
    ] {
        assert!(is_id_pak(stock), "{stock} must never be downloaded");
    }
    for custom in [
        "etmain/pak3",
        "etmain/pak10",
        "legacy/pak0",
        "etmain/mp_bin2",
    ] {
        assert!(!is_id_pak(custom), "{custom} is a normal pak");
    }
    let refs = vec![
        (1, "etmain/mp_bin".to_owned()),
        (2, "etmain/pak3".to_owned()),
    ];
    let missing =
        missing_downloads(&refs, &HashSet::new(), "etmain", |_| false, NO_HISTORY).unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].remote, "etmain/pak3.pk3");
}

#[test]
fn download_targets_are_limited_to_etmain_and_the_server_fs_game() {
    let refs = vec![
        (1, "etmain/map_a".to_owned()),
        (2, "legacy/mod_b".to_owned()),
        (3, "etpro/other".to_owned()),
        (4, "LEGACY/mod_c".to_owned()),
    ];
    let missing =
        missing_downloads(&refs, &HashSet::new(), "legacy", |_| false, NO_HISTORY).unwrap();
    let locals: Vec<&str> = missing.iter().map(|m| m.local.as_str()).collect();
    assert_eq!(
        locals,
        [
            "etmain/dlcache/map_a.pk3",
            "legacy/dlcache/mod_b.pk3",
            "legacy/dlcache/mod_c.pk3"
        ]
    );
    // The server-side name is requested verbatim.
    assert_eq!(missing[2].remote, "LEGACY/mod_c.pk3");
    // Without a mod only `etmain` is writable.
    let missing =
        missing_downloads(&refs, &HashSet::new(), "etmain", |_| false, NO_HISTORY).unwrap();
    assert_eq!(missing.len(), 1);
}

#[test]
fn community_pak_names_are_downloaded_and_traversal_is_not() {
    let refs = vec![
        (1, "etmain/~server_pack".to_owned()),
        (2, "etmain/map+(v2)".to_owned()),
        (3, "legacy/!first@#$%^=,".to_owned()),
        (4, "etmain/../evil".to_owned()),
        (5, "etmain/a:b".to_owned()),
        (6, "etmain/a|b".to_owned()),
        (7, "etmain/sub/deep".to_owned()),
        (8, "etmain/.hidden".to_owned()),
    ];
    let missing =
        missing_downloads(&refs, &HashSet::new(), "legacy", |_| false, NO_HISTORY).unwrap();
    let remotes: Vec<&str> = missing.iter().map(|m| m.remote.as_str()).collect();
    assert_eq!(
        remotes,
        [
            "etmain/~server_pack.pk3",
            "etmain/map+(v2).pk3",
            "legacy/!first@#$%^=,.pk3"
        ]
    );
    for file in &missing {
        etgold_vfs::sanitize_local_download_path(&file.local).expect("local name is installable");
    }
}

#[test]
fn udp_download_past_32768_blocks_stays_in_sequence() {
    let home = temp_home("udp-many-blocks");
    // Stored entry of incompressible-looking bytes: one byte per block > 32,768 blocks.
    let data: Vec<u8> = (0..33_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
    let payload = pk3_bytes(&[("maps/big.bsp", &data)]);
    let checksum = pk3_checksum(&payload, &home);
    let mut driver = DownloadDriver::default();
    driver.start(
        vec![PendingDownload {
            remote: "etmain/~big.pk3".to_owned(),
            local: "etmain/~big.pk3".to_owned(),
            checksum,
        }],
        home.clone(),
        None,
    );
    let total = i32::try_from(payload.len()).unwrap();
    for (i, byte) in payload.iter().enumerate() {
        let n = u32::try_from(i).unwrap();
        let size = (n == 0).then_some(total);
        let step = driver.on_message(block(n as u16, size, std::slice::from_ref(byte)));
        assert_eq!(step.commands, vec![format!("nextdl {n}")], "block {n}");
    }
    let eof = u32::try_from(payload.len()).unwrap();
    assert!(eof > 32_768);
    let step = driver.on_message(block(eof as u16, None, &[]));
    assert_eq!(step.commands, vec![format!("nextdl {eof}")]);
    assert!(step.error.is_none());
    assert!(driver.complete);
    assert_eq!(
        std::fs::read(home.join("etmain/~big.pk3")).unwrap(),
        payload
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn existing_file_with_other_checksum_downloads_to_checksum_name() {
    let missing = missing_downloads(
        &refs(),
        &HashSet::new(),
        "legacy",
        |p| p.contains("goldrush"),
        NO_HISTORY,
    )
    .unwrap();
    assert_eq!(missing[0].local, "etmain/dlcache/goldrush_te.000000de.pk3");
    assert_eq!(missing[0].remote, "etmain/goldrush_te.pk3");
    assert_eq!(missing[0].checksum, 222);
}

#[test]
fn redownloading_the_same_pak_is_a_checksum_error_and_traversal_is_skipped() {
    let err = missing_downloads(
        &refs(),
        &HashSet::new(),
        "legacy",
        |_| false,
        &DownloadHistory {
            mounted: vec!["etmain/goldrush_te.pk3".to_owned()],
            unmounted: Vec::new(),
        },
    )
    .unwrap_err();
    assert!(err.contains("checksum"));
    let evil = vec![
        (5, "../etc/passwd".to_owned()),
        (6, "etmain/a/b".to_owned()),
        (7, "../etmain".to_owned()),
    ];
    assert!(
        missing_downloads(&evil, &HashSet::new(), "etmain", |_| false, NO_HISTORY)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn www_base_url_strips_the_remote_name() {
    assert_eq!(
        www_base_url("http://dl.example.com/et/etmain/map.pk3", "etmain/map.pk3").as_deref(),
        Some("http://dl.example.com/et")
    );
    assert_eq!(
        www_base_url("ftp://x/etmain/map.pk3", "etmain/map.pk3"),
        None
    );
    assert_eq!(www_base_url("http://x/other.pk3", "etmain/map.pk3"), None);
}

#[test]
fn www_base_url_rejects_query_fragment_and_userinfo_injection() {
    for url in [
        "http://127.0.0.1:8080/internal?x=/etmain/a.pk3",
        "http://dl.example.com/#/etmain/a.pk3",
        "http://user:pw@dl.example.com/etmain/a.pk3",
        "http://dl.example.com@169.254.169.254/etmain/a.pk3",
        "http:///etmain/a.pk3",
        "http://dl example.com/etmain/a.pk3",
    ] {
        assert_eq!(www_base_url(url, "etmain/a.pk3"), None, "{url}");
    }
}

#[test]
fn rate_and_eta_follow_samples() {
    let mut rate = RateEstimator::default();
    assert_eq!(rate.sample(0.0, 0), 0.0);
    let r = rate.sample(1.0, 1000);
    assert!((r - 1000.0).abs() < 1e-6);
    assert_eq!(eta_secs(1000, Some(5000), r), Some(4.0));
    assert_eq!(eta_secs(1000, None, r), None);
    assert_eq!(eta_secs(5000, Some(5000), r), None);
}

#[test]
fn udp_blocks_are_acknowledged_verified_and_complete_the_batch() {
    let home = temp_home("udp-ok");
    let payload = pk3_bytes(&[("maps/test_dl.bsp", b"bsp-data")]);
    let checksum = pk3_checksum(&payload, &home);
    let mut driver = DownloadDriver::default();
    let first = driver.start(
        vec![PendingDownload {
            remote: "etmain/test_dl.pk3".to_owned(),
            local: "etmain/test_dl.pk3".to_owned(),
            checksum,
        }],
        home.clone(),
        None,
    );
    assert_eq!(first, vec!["download etmain/test_dl.pk3".to_owned()]);
    let (head, tail) = payload.split_at(payload.len() / 2);
    let total = i32::try_from(payload.len()).unwrap();
    let step = driver.on_message(block(0, Some(total), head));
    assert_eq!(step.commands, vec!["nextdl 0".to_owned()]);
    let (progress, _) = driver.progress(0.0).unwrap();
    assert_eq!(
        (progress.bytes_received, progress.total_bytes),
        (head.len() as u64, Some(payload.len() as u64))
    );
    // A stale block is ignored without an ack.
    let stale = driver.on_message(block(0, None, &[9]));
    assert!(stale.commands.is_empty());
    let step = driver.on_message(block(1, None, tail));
    assert_eq!(step.commands, vec!["nextdl 1".to_owned()]);
    let step = driver.on_message(block(2, None, &[]));
    assert_eq!(step.commands, vec!["nextdl 2".to_owned()]);
    assert!(step.error.is_none());
    assert!(driver.complete);
    assert_eq!(driver.downloaded().names(), ["etmain/test_dl.pk3"]);
    let installed = std::fs::read(home.join("etmain/test_dl.pk3")).unwrap();
    assert_eq!(installed, payload);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn udp_checksum_mismatch_or_garbage_aborts_without_installing() {
    let home = temp_home("udp-bad");
    let payload = pk3_bytes(&[("maps/evil.bsp", b"evil")]);
    for (data, checksum) in [
        (payload.clone(), 0x1234_5678),
        (b"<html>404</html>".to_vec(), 0),
    ] {
        let mut driver = DownloadDriver::default();
        driver.start(
            vec![PendingDownload {
                remote: "etmain/evil.pk3".to_owned(),
                local: "etmain/evil.pk3".to_owned(),
                checksum,
            }],
            home.clone(),
            None,
        );
        driver.on_message(block(0, None, &data));
        let step = driver.on_message(block(1, None, &[]));
        assert!(step.commands.contains(&"stopdl".to_owned()));
        assert!(step.error.is_some());
        assert!(!driver.complete);
        assert!(driver.downloaded().is_empty());
        assert!(!home.join("etmain/evil.pk3").exists());
        assert!(!home.join("etmain/evil.pk3.tmp").exists());
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn udp_truncated_transfer_is_an_error() {
    let home = temp_home("udp-short");
    let payload = pk3_bytes(&[("maps/short.bsp", b"short")]);
    let mut driver = DownloadDriver::default();
    driver.start(
        vec![PendingDownload {
            remote: "etmain/short.pk3".to_owned(),
            local: "etmain/short.pk3".to_owned(),
            checksum: 0,
        }],
        home.clone(),
        None,
    );
    let announced = i32::try_from(payload.len() + 100).unwrap();
    driver.on_message(block(0, Some(announced), &payload));
    let step = driver.on_message(block(1, None, &[]));
    assert!(step.error.is_some());
    assert!(!home.join("etmain/short.pk3").exists());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn udp_oversized_announcement_is_an_error_not_a_skip() {
    let home = temp_home("udp-big");
    let mut driver = DownloadDriver::default();
    driver.start(
        vec![
            PendingDownload {
                remote: "etmain/big.pk3".to_owned(),
                local: "etmain/big.pk3".to_owned(),
                checksum: 0,
            },
            PendingDownload {
                remote: "etmain/next.pk3".to_owned(),
                local: "etmain/next.pk3".to_owned(),
                checksum: 1,
            },
        ],
        home.clone(),
        None,
    );
    let step = driver.on_message(block(0, Some(i32::MAX), b"x"));
    assert_eq!(step.commands, vec!["stopdl".to_owned()]);
    assert!(step.error.is_some());
    assert!(driver.downloaded().is_empty());
    let _ = std::fs::remove_dir_all(&home);
}

/// Feeds an HTTP worker result straight into the driver, preserving any `speculative` flag.
fn fake_http(driver: &mut DownloadDriver, result: Result<(), HttpFailure>) {
    let (tx, rx) = channel();
    tx.send(HttpUpdate::Done(result)).unwrap();
    if let Some(cur) = driver.current.as_mut() {
        let speculative = matches!(
            cur.transfer,
            Transfer::Http {
                speculative: true,
                ..
            }
        );
        cur.transfer = Transfer::Http {
            transfer: HttpTransfer {
                cancel: Arc::new(AtomicBool::new(false)),
                rx: Mutex::new(rx),
            },
            speculative,
        };
    }
}

fn two_files() -> Vec<PendingDownload> {
    ["etmain/one.pk3", "etmain/two.pk3"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| PendingDownload {
            remote: name.to_owned(),
            local: name.to_owned(),
            checksum: i as i32,
        })
        .collect()
}

#[test]
fn disconnected_www_download_batches_remaining_files_before_reconnecting() {
    let mut driver = DownloadDriver::default();
    driver.start(two_files(), std::env::temp_dir(), None);
    driver.reconnect_after = true;
    driver.www_base = Some("http://192.0.2.1/et".to_owned());

    // File 1 completes: stays active and immediately starts file 2 from `www_base` without
    // sending any commands on the dead connection or reconnecting yet.
    fake_http(&mut driver, Ok(()));
    let step = driver.poll_http();
    assert!(step.commands.is_empty());
    assert!(step.error.is_none());
    assert!(!driver.complete);
    assert!(driver.is_active());
    assert_eq!(driver.file_number(), 2);
    assert_eq!(driver.transport_label(), "HTTP");
    assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);

    // File 2 completes: now the whole batch finishes and triggers a single reconnect.
    fake_http(&mut driver, Ok(()));
    let step = driver.poll_http();
    assert!(step.commands.is_empty());
    assert!(step.error.is_none());
    assert!(driver.complete);
    assert!(driver.reconnect_after);
    assert_eq!(
        driver.downloaded().names(),
        ["etmain/one.pk3", "etmain/two.pk3"]
    );
}

#[test]
fn disconnected_www_speculative_failure_reconnects_cleanly_for_remaining_files() {
    let mut driver = DownloadDriver::default();
    driver.start(two_files(), std::env::temp_dir(), None);
    driver.reconnect_after = true;
    driver.www_base = Some("http://192.0.2.1/et".to_owned());

    // File 1 succeeds, starting speculative file 2.
    fake_http(&mut driver, Ok(()));
    let _ = driver.poll_http();
    assert_eq!(driver.file_number(), 2);

    // File 2 isn't on the shared FastDL base (404): finish batch cleanly to reconnect once and
    // let the server redirect/serve file 2 instead of aborting with a disconnect error.
    fake_http(&mut driver, Err(failure("404")));
    let step = driver.poll_http();
    assert!(step.commands.is_empty());
    assert!(step.error.is_none());
    assert!(driver.complete);
    assert!(driver.reconnect_after);
    assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);
}

#[test]
fn automatic_reconnect_keeps_the_download_history_but_a_new_connection_does_not() {
    let server: SocketAddr = "203.0.113.5:27960".parse().unwrap();
    let mut driver = DownloadDriver::default();
    driver.start(two_files(), std::env::temp_dir(), Some(server));
    driver.reconnect_after = true;
    fake_http(&mut driver, Ok(()));
    driver.poll_http();
    driver.prepare_reconnect();
    driver.reset();
    assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);
    assert!(!driver.is_active());
    // The reconnect's gamestate still references a mismatching one.pk3: error, no loop.
    let refs = vec![(0, "etmain/one".to_owned()), (1, "etmain/two".to_owned())];
    let err = missing_downloads(
        &refs,
        &HashSet::new(),
        "etmain",
        |_| false,
        driver.downloaded(),
    )
    .unwrap_err();
    assert!(err.contains("etmain/one.pk3"));
    // A manual disconnect / connect forgets it.
    driver.reset();
    assert!(driver.downloaded().is_empty());
}

#[test]
fn failed_www_download_falls_back_to_udp_when_connected() {
    let mut driver = DownloadDriver::default();
    driver.start(two_files(), std::env::temp_dir(), None);
    fake_http(
        &mut driver,
        Err(HttpFailure {
            checksum: false,
            message: "404".to_owned(),
        }),
    );
    let step = driver.poll_http();
    assert_eq!(step.commands, vec!["wwwdl fail".to_owned()]);
    assert!(step.error.is_none());
    assert!(driver.downloaded().is_empty());

    fake_http(
        &mut driver,
        Err(HttpFailure {
            checksum: true,
            message: "bad".to_owned(),
        }),
    );
    let step = driver.poll_http();
    assert_eq!(step.commands, vec!["wwwdl chkfail".to_owned()]);

    // With `DL_FLAG_DISCON` there is no server to fall back to.
    driver.reconnect_after = true;
    fake_http(
        &mut driver,
        Err(HttpFailure {
            checksum: false,
            message: "Download of etmain/one.pk3 failed".to_owned(),
        }),
    );
    let step = driver.poll_http();
    assert!(step.commands.is_empty());
    assert!(step.error.is_some());
}

#[test]
fn udp_fallback_for_a_later_file_keeps_earlier_verified_downloads() {
    let home = temp_home("fallback-batch");
    let two = pk3_bytes(&[("maps/two.bsp", b"two-data")]);
    let two_sum = pk3_checksum(&two, &home);
    let one_sum = 77;
    let pending = |name: &str, checksum: i32| PendingDownload {
        remote: name.to_owned(),
        local: name.to_owned(),
        checksum,
    };
    let mut driver = DownloadDriver::default();
    driver.start(
        vec![
            pending("etmain/one.pk3", one_sum),
            pending("etmain/two.pk3", two_sum),
        ],
        home.clone(),
        None,
    );
    // one.pk3 arrives (verified) over HTTP; two.pk3 is missing from the FastDL host.
    fake_http(&mut driver, Ok(()));
    let step = driver.poll_http();
    assert_eq!(
        step.commands,
        vec![
            "wwwdl done".to_owned(),
            "download etmain/two.pk3".to_owned(),
        ]
    );
    fake_http(&mut driver, Err(failure("404")));
    let step = driver.poll_http();
    assert_eq!(step.commands, vec!["wwwdl fail".to_owned()]);
    assert!(step.error.is_none());
    assert!(!driver.complete);

    // `SV_WWWDownload_f` resends the gamestate; the VFS is not remounted mid-batch, so
    // one.pk3 is on disk but not mounted. It must not read as a checksum mismatch.
    let refs = vec![
        (one_sum, "etmain/one".to_owned()),
        (two_sum, "etmain/two".to_owned()),
    ];
    let files = missing_downloads(
        &refs,
        &HashSet::new(),
        "etmain",
        |rel| rel == "etmain/dlcache/one.pk3",
        driver.downloaded(),
    )
    .unwrap();
    assert_eq!(
        files,
        vec![PendingDownload {
            remote: "etmain/two.pk3".to_owned(),
            local: "etmain/dlcache/two.pk3".to_owned(),
            checksum: two_sum,
        }]
    );

    // `Com_NextDownload` again: the server falls back to UDP for two.pk3.
    assert_eq!(
        driver.start(files, home.clone(), None),
        vec!["download etmain/two.pk3".to_owned()]
    );
    let total = i32::try_from(two.len()).unwrap();
    let step = driver.on_message(block(0, Some(total), &two));
    assert_eq!(step.commands, vec!["nextdl 0".to_owned()]);
    let step = driver.on_message(block(1, None, &[]));
    assert!(step.error.is_none());
    assert!(driver.complete);
    assert_eq!(
        driver.downloaded().names(),
        ["etmain/one.pk3", "etmain/two.pk3"]
    );
    assert_eq!(
        std::fs::read(home.join("etmain/dlcache/two.pk3")).unwrap(),
        two
    );

    // Once the batch is mounted, still needing one.pk3 is a real checksum mismatch.
    let err = missing_downloads(
        &refs,
        &HashSet::new(),
        "etmain",
        |_| true,
        driver.downloaded(),
    )
    .unwrap_err();
    assert!(err.contains("etmain/one.pk3"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn redirect_with_checksum_named_local_file_still_uses_http() {
    let mut driver = DownloadDriver::default();
    driver.start(
        vec![PendingDownload {
            remote: "etmain/map.pk3".to_owned(),
            local: "etmain/map.0000002a.pk3".to_owned(),
            checksum: 42,
        }],
        temp_home("http-local"),
        None,
    );
    let step = driver.on_message(DownloadMessage::WwwRedirect {
        url: "http://192.0.2.1/et/etmain/map.pk3".to_owned(),
        size: 10,
        flags: 0,
    });
    assert_eq!(step.commands, vec!["wwwdl ack".to_owned()]);
    assert_eq!(driver.transport_label(), "HTTP");
    driver.cancel();
}

#[test]
fn injected_redirect_url_falls_back_to_udp() {
    let mut driver = DownloadDriver::default();
    driver.start(two_files(), std::env::temp_dir(), None);
    let step = driver.on_message(DownloadMessage::WwwRedirect {
        url: "http://127.0.0.1:8080/internal?x=/etmain/one.pk3".to_owned(),
        size: 0,
        flags: DL_FLAG_DISCON,
    });
    assert_eq!(
        step.commands,
        vec!["wwwdl ack".to_owned(), "wwwdl fail".to_owned()]
    );
    assert!(!driver.reconnect_after);
    assert_eq!(driver.transport_label(), "UDP");
}

#[test]
fn server_errors_and_fallback_urls_drop_the_connection() {
    let mut driver = DownloadDriver::default();
    driver.start(
        vec![PendingDownload {
            remote: "etmain/x.pk3".to_owned(),
            local: "etmain/x.pk3".to_owned(),
            checksum: 0,
        }],
        std::env::temp_dir(),
        None,
    );
    let step = driver.on_message(DownloadMessage::WwwRedirect {
        url: "https://example.com/get-maps".to_owned(),
        size: 0,
        flags: DL_FLAG_URL,
    });
    assert!(step.error.unwrap().contains("https://example.com/get-maps"));
    let step = driver.on_message(DownloadMessage::Error("File not found".to_owned()));
    assert_eq!(step.error.as_deref(), Some("File not found"));
}

// ---- community mirror fallback (#221) ----

/// Mirror URL that the SSRF filter refuses without any network I/O (no private server).
const OFFLINE_MIRROR: &str = "http://127.0.0.1:9/pk3";

fn mirror_entry(checksum: i32, name: &str) -> MirrorEntry {
    MirrorEntry {
        checksum,
        sha256: "a".repeat(64),
        size: 10,
        canonical_name: name.to_owned(),
        encoding: etgold_vfs::MirrorEncoding::Identity,
        transfer_size: None,
    }
}

/// Installs an already-loaded mirror catalog.
fn with_mirror(driver: &mut DownloadDriver, index: MirrorIndex) {
    let urls = vec![OFFLINE_MIRROR.to_owned()];
    let indices: LoadedIndices = Arc::new(OnceLock::new());
    indices.set(vec![(urls[0].clone(), index)]).unwrap();
    driver.set_mirror_settings(MirrorSettings {
        enabled: true,
        urls: urls.clone(),
    });
    driver.catalog = Some(MirrorCatalog {
        urls,
        indices,
        cancel: Arc::new(AtomicBool::new(false)),
    });
}

/// Feeds a mirror worker result straight into the driver, preserving any `speculative` flag.
fn fake_mirror(driver: &mut DownloadDriver, result: Result<(), HttpFailure>) {
    let (tx, rx) = channel();
    tx.send(HttpUpdate::Done(result)).unwrap();
    if let Some(cur) = driver.current.as_mut() {
        let speculative = matches!(
            cur.transfer,
            Transfer::Mirror {
                speculative: true,
                ..
            }
        );
        cur.transfer = Transfer::Mirror {
            transfer: HttpTransfer {
                cancel: Arc::new(AtomicBool::new(false)),
                rx: Mutex::new(rx),
            },
            after_http_failure: None,
            speculative,
        };
    }
}

fn failure(message: &str) -> HttpFailure {
    HttpFailure {
        checksum: false,
        message: message.to_owned(),
    }
}

#[test]
fn mirror_cvars_default_to_the_community_mirror_and_can_be_cleared() {
    let mut reg = CvarRegistry::new();
    register_mirror_cvars(&mut reg);
    let settings = MirrorSettings::from_cvars(&reg);
    assert!(settings.active());
    assert_eq!(settings.urls, parse_mirror_urls(DEFAULT_MIRROR_URLS));
    reg.set("cl_mirrorURLs", "https://a.example/m, https://b.example/m/")
        .unwrap();
    assert_eq!(
        MirrorSettings::from_cvars(&reg).urls,
        ["https://a.example/m", "https://b.example/m"]
    );
    reg.set("cl_mirrorURLs", "").unwrap();
    assert!(!MirrorSettings::from_cvars(&reg).active());
    reg.set("cl_mirrorURLs", "https://a.example/m").unwrap();
    reg.set("cl_mirrorFallback", "0").unwrap();
    assert!(!MirrorSettings::from_cvars(&reg).active());
}

#[test]
fn fallback_order_is_server_http_then_mirror_then_server_udp() {
    let home = temp_home("mirror-order");
    let mut driver = DownloadDriver::default();
    with_mirror(
        &mut driver,
        MirrorIndex::from_entries([mirror_entry(0, "etmain/one.pk3")]),
    );
    driver.start(two_files(), home.clone(), None);

    // 1. Server FastDL is always tried first.
    let redirect = DownloadMessage::WwwRedirect {
        url: "http://192.0.2.1/et/etmain/one.pk3".to_owned(),
        size: 10,
        flags: 0,
    };
    let step = driver.on_message(redirect.clone());
    assert_eq!(step.commands, vec!["wwwdl ack".to_owned()]);
    assert_eq!(driver.transport_label(), "HTTP");
    fake_http(&mut driver, Err(failure("503")));
    let step = driver.poll_http();
    assert_eq!(step.commands, vec!["wwwdl fail".to_owned()]);

    // 2. The server falls back to UDP: stop it and use the mirror instead.
    let step = driver.on_message(block(0, Some(10), b"0123456789"));
    assert_eq!(step.commands, vec!["stopdl".to_owned()]);
    assert!(step.error.is_none());
    assert_eq!(driver.transport_label(), "MIRROR");
    // Stray UDP blocks are ignored while the mirror runs.
    assert!(driver.on_message(block(1, None, b"x")).commands.is_empty());

    // 3. Mirror failure: re-request the file from the server over UDP.
    fake_mirror(&mut driver, Err(failure("sha mismatch")));
    let step = driver.poll_http();
    assert_eq!(step.commands, vec!["download etmain/one.pk3".to_owned()]);
    assert!(step.error.is_none());
    assert_eq!(driver.transport_label(), "UDP");
    // A repeated redirect does not loop through the broken FastDL host again.
    let step = driver.on_message(redirect);
    assert_eq!(
        step.commands,
        vec!["wwwdl ack".to_owned(), "wwwdl fail".to_owned()]
    );
    let step = driver.on_message(block(0, Some(10), b"0123456789"));
    assert_eq!(step.commands, vec!["nextdl 0".to_owned()]);
    assert_eq!(driver.transport_label(), "UDP");
    driver.cancel();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn mirror_miss_or_disabled_mirrors_go_straight_to_udp() {
    let home = temp_home("mirror-miss");
    for mirrored in [false, true] {
        let mut driver = DownloadDriver::default();
        if mirrored {
            // Loaded index without this pak: no `stopdl`, no HTTP request.
            with_mirror(
                &mut driver,
                MirrorIndex::from_entries([mirror_entry(99, "etmain/one.pk3")]),
            );
        }
        driver.start(two_files(), home.clone(), None);
        let step = driver.on_message(block(0, Some(10), b"0123456789"));
        assert_eq!(step.commands, vec!["nextdl 0".to_owned()], "{mirrored}");
        assert_eq!(driver.transport_label(), "UDP");
        driver.cancel();
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn mirror_success_continues_the_batch_without_wwwdl_done() {
    let mut driver = DownloadDriver::default();
    with_mirror(
        &mut driver,
        MirrorIndex::from_entries([mirror_entry(0, "etmain/one.pk3")]),
    );
    driver.start(two_files(), temp_home("mirror-ok"), None);
    let step = driver.on_message(block(0, None, b"x"));
    assert_eq!(step.commands, vec!["stopdl".to_owned()]);
    fake_mirror(&mut driver, Ok(()));
    let step = driver.poll_http();
    assert_eq!(step.commands, vec!["download etmain/two.pk3".to_owned()]);
    assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);
    assert_eq!(driver.file_number(), 2);
    driver.cancel();
}

#[test]
fn disconnected_http_failure_is_rescued_by_a_mirror() {
    let mut driver = DownloadDriver::default();
    with_mirror(
        &mut driver,
        MirrorIndex::from_entries([mirror_entry(0, "etmain/one.pk3")]),
    );
    driver.start(two_files(), temp_home("mirror-discon"), None);
    driver.reconnect_after = true;
    fake_http(&mut driver, Err(failure("timeout")));
    let step = driver.poll_http();
    assert!(step.error.is_none());
    assert!(step.commands.is_empty());
    assert_eq!(driver.transport_label(), "MIRROR");
    fake_mirror(&mut driver, Ok(()));
    let step = driver.poll_http();
    assert!(step.commands.is_empty());
    assert!(driver.complete);
    assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);

    // Without a mirror copy the disconnected failure still drops the connection.
    let mut driver = DownloadDriver::default();
    driver.start(two_files(), temp_home("mirror-discon2"), None);
    driver.reconnect_after = true;
    fake_http(&mut driver, Err(failure("timeout")));
    assert!(driver.poll_http().error.is_some());
}

#[test]
fn reset_keeps_mirror_settings_and_cancel_stops_mirror_transfers() {
    let mut driver = DownloadDriver::default();
    with_mirror(
        &mut driver,
        MirrorIndex::from_entries([mirror_entry(0, "etmain/one.pk3")]),
    );
    driver.start(two_files(), temp_home("mirror-cancel"), None);
    driver.on_message(block(0, None, b"x"));
    let cancel = match &driver.current.as_ref().unwrap().transfer {
        Transfer::Mirror { transfer: http, .. } => Arc::clone(&http.cancel),
        _ => panic!("expected a mirror transfer"),
    };
    driver.reset();
    assert!(cancel.load(Ordering::Relaxed));
    assert!(!driver.is_active());
    assert!(driver.mirrors.active());
    assert!(driver.catalog.is_none(), "indices reload per connection");
}

/// Minimal loopback HTTP server answering `count` requests from `files` (404 otherwise).
fn serve_files(
    files: Vec<(String, Vec<u8>)>,
    count: usize,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::Read;
    const NOT_FOUND: &[u8] =
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let mut paths = Vec::new();
        for _ in 0..count {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = request
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            let body = files.iter().find(|(p, _)| *p == path).map(|(_, b)| b);
            let mut response = match body {
                Some(body) => format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes(),
                None => NOT_FOUND.to_vec(),
            };
            if let Some(body) = body {
                response.extend_from_slice(body);
            }
            let _ = stream.write_all(&response);
            paths.push(path);
        }
        paths
    });
    (format!("127.0.0.1:{}", addr.port()), handle)
}

#[test]
fn udp_only_server_pak_is_fetched_and_verified_from_a_loopback_mirror() {
    fetch_from_loopback_mirror("mirror-e2e", etgold_vfs::MirrorEncoding::Identity);
}

#[test]
fn compressed_mirror_objects_are_unpacked_before_install() {
    use etgold_vfs::MirrorEncoding;
    fetch_from_loopback_mirror("mirror-e2e-gz", MirrorEncoding::Gzip);
    fetch_from_loopback_mirror("mirror-e2e-zst", MirrorEncoding::Zstd);
    fetch_from_loopback_mirror("mirror-e2e-zip", MirrorEncoding::Zip);
}

/// Packs one pak as an `encoding` mirror object, serves it from a loopback mirror and
/// checks that the UDP-only server's pak is installed byte-identical to the original.
fn fetch_from_loopback_mirror(label: &str, encoding: etgold_vfs::MirrorEncoding) {
    let home = temp_home(label);
    let payload = pk3_bytes(&[("maps/mirrored.bsp", b"mirrored-bsp")]);
    let checksum = pk3_checksum(&payload, &home);
    let source = home.join("src/mirrored.pk3");
    let packed = home.join("src/object");
    std::fs::create_dir_all(home.join("src")).unwrap();
    std::fs::write(&source, &payload).unwrap();
    let transfer = etgold_vfs::encode_object(&source, &encoding, "mirrored.pk3", &packed).unwrap();
    let object = std::fs::read(&packed).unwrap();
    let compressed = encoding != etgold_vfs::MirrorEncoding::Identity;
    let entry = MirrorEntry {
        checksum,
        sha256: etgold_vfs::sha256_hex(&payload),
        size: payload.len() as u64,
        canonical_name: "etmain/mirrored.pk3".to_owned(),
        encoding,
        transfer_size: compressed.then_some(transfer),
    };
    let index = MirrorIndex::from_entries([entry.clone()]);
    let (host, server) = serve_files(
        vec![
            ("/m/index.tsv.gz".to_owned(), index.to_tsv_gz().unwrap()),
            (format!("/m/{}", entry.object_name()), object),
        ],
        2,
    );
    let mut driver = DownloadDriver::default();
    driver.set_mirror_settings(MirrorSettings {
        enabled: true,
        urls: vec![format!("http://{host}/m")],
    });
    // LAN game server: private mirrors are reachable.
    let lan: SocketAddr = "127.0.0.1:27960".parse().unwrap();
    let files = vec![
        PendingDownload {
            remote: "etmain/mirrored.pk3".to_owned(),
            local: "etmain/mirrored.pk3".to_owned(),
            checksum,
        },
        PendingDownload {
            remote: "etmain/after.pk3".to_owned(),
            local: "etmain/after.pk3".to_owned(),
            checksum: 1,
        },
    ];
    driver.start(files, home.clone(), Some(lan));
    let step = driver.on_message(block(0, Some(4), b"slow"));
    assert_eq!(step.commands, vec!["stopdl".to_owned()]);

    let deadline = Instant::now() + Duration::from_secs(20);
    let step = loop {
        let step = driver.poll_http();
        if !step.commands.is_empty() || step.error.is_some() {
            break step;
        }
        assert!(Instant::now() < deadline, "mirror download timed out");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(step.error.is_none(), "{:?}", step.error);
    assert_eq!(step.commands, vec!["download etmain/after.pk3".to_owned()]);
    assert_eq!(
        std::fs::read(home.join("etmain/mirrored.pk3")).unwrap(),
        payload
    );
    let paths = server.join().unwrap();
    assert_eq!(paths[1], format!("/m/{}", entry.object_name()));
    driver.cancel();
    let _ = std::fs::remove_dir_all(&home);
}

/// Builds a ZIP wrapper mimicking `etlegacy-mod-v<ver>.zip` containing `legacy_v<ver>.pk3`.
fn etlegacy_mod_zip(version: &str, pk3_payload: &[u8]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zip.start_file(format!("legacy_v{version}.pk3"), opts)
            .unwrap();
        zip.write_all(pk3_payload).unwrap();
        zip.start_file("qagame.mp.x86_64.so", opts).unwrap();
        zip.write_all(b"dummy-so").unwrap();
        zip.finish().unwrap();
    }
    buf.into_inner()
}

#[test]
fn official_etlegacy_pk3_downloads_from_official_mirror_instead_of_udp() {
    let home = temp_home("official-etlegacy-udp");
    let payload = pk3_bytes(&[("scripts/legacy.shader", b"official-legacy-2840")]);
    let checksum = pk3_checksum(&payload, &home);
    let mod_zip = etlegacy_mod_zip("2.84.0", &payload);
    let zip_sha = etgold_vfs::sha256_hex(&mod_zip);
    let list_html =
        br#"<a href="/download/release/2840"><span class="dl-release-version">2.84.0</span></a>"#
            .to_vec();
    let release_html = format!(
        r#"<a data-href="/download/file/727" title="etlegacy-mod-v2.84.0.zip">Download</a>
           <dl><dt>Archive</dt><dd>etlegacy-mod-v2.84.0.zip</dd>
           <dt>SHA-256</dt><dd>{zip_sha}</dd></dl>"#
    )
    .into_bytes();

    let (host, server) = serve_files(
        vec![
            ("/download/release/list".to_owned(), list_html),
            ("/download/release/2840".to_owned(), release_html),
            ("/download/file/727".to_owned(), mod_zip),
        ],
        3,
    );

    let mut driver = DownloadDriver::default();
    // Even with empty community mirror URLs, `cl_mirrorFallback 1` uses the official mirror.
    driver.set_mirror_settings(MirrorSettings {
        enabled: true,
        urls: Vec::new(),
    });
    driver.set_official_etlegacy_base(Some(format!("http://{host}")));
    let lan: SocketAddr = "127.0.0.1:27960".parse().unwrap();
    driver.start(
        vec![PendingDownload {
            remote: "legacy/legacy_v2.84.0.pk3".to_owned(),
            local: "legacy/legacy_v2.84.0.pk3".to_owned(),
            checksum,
        }],
        home.clone(),
        Some(lan),
    );

    // Server tries to send slow UDP block 0: driver stops UDP and fetches from official mirror.
    let step = driver.on_message(block(0, Some(payload.len() as i32), b"slow"));
    assert_eq!(step.commands, vec!["stopdl".to_owned()]);
    assert_eq!(driver.transport_label(), "MIRROR");

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let step = driver.poll_http();
        assert!(step.error.is_none(), "{:?}", step.error);
        if driver.complete {
            break;
        }
        assert!(Instant::now() < deadline, "official mirror timed out");
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(
        std::fs::read(home.join("legacy/legacy_v2.84.0.pk3")).unwrap(),
        payload
    );
    let paths = server.join().unwrap();
    assert_eq!(
        paths,
        vec![
            "/download/release/list",
            "/download/release/2840",
            "/download/file/727"
        ]
    );
    driver.cancel();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn official_etlegacy_pk3_recovers_from_fastdl_checksum_mismatch() {
    let home = temp_home("official-etlegacy-chkfail");
    let good_payload = pk3_bytes(&[("scripts/legacy.shader", b"official-good")]);
    let bad_payload = pk3_bytes(&[("scripts/legacy.shader", b"corrupt-server-fastdl")]);
    let checksum = pk3_checksum(&good_payload, &home);
    let mod_zip = etlegacy_mod_zip("2.84.0", &good_payload);
    let zip_sha = etgold_vfs::sha256_hex(&mod_zip);
    let list_html =
        br#"<a href="/download/release/2840"><span class="dl-release-version">2.84.0</span></a>"#
            .to_vec();
    let release_html = format!(
        r#"<a data-href="/download/file/727" title="etlegacy-mod-v2.84.0.zip">Download</a>
           <dl><dt>Archive</dt><dd>etlegacy-mod-v2.84.0.zip</dd>
           <dt>SHA-256</dt><dd>{zip_sha}</dd></dl>"#
    )
    .into_bytes();

    // Single mock server serves the mismatched FastDL file + the official release pages.
    let (host, server) = serve_files(
        vec![
            ("/fastdl/legacy/legacy_v2.84.0.pk3".to_owned(), bad_payload),
            ("/download/release/list".to_owned(), list_html),
            ("/download/release/2840".to_owned(), release_html),
            ("/download/file/727".to_owned(), mod_zip),
        ],
        4,
    );

    let mut driver = DownloadDriver::default();
    driver.set_mirror_settings(MirrorSettings {
        enabled: true,
        urls: Vec::new(),
    });
    driver.set_official_etlegacy_base(Some(format!("http://{host}")));
    let lan: SocketAddr = "127.0.0.1:27960".parse().unwrap();
    driver.start(
        vec![PendingDownload {
            remote: "legacy/legacy_v2.84.0.pk3".to_owned(),
            local: "legacy/legacy_v2.84.0.pk3".to_owned(),
            checksum,
        }],
        home.clone(),
        Some(lan),
    );

    let step = driver.on_message(DownloadMessage::WwwRedirect {
        url: format!("http://{host}/fastdl/legacy/legacy_v2.84.0.pk3"),
        size: 0,
        flags: 0,
    });
    assert_eq!(step.commands, vec!["wwwdl ack".to_owned()]);

    let deadline = Instant::now() + Duration::from_secs(20);
    let finish = loop {
        let step = driver.poll_http();
        assert!(step.error.is_none(), "{:?}", step.error);
        if !step.commands.is_empty() {
            break step;
        }
        assert!(Instant::now() < deadline, "recovery timed out");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(finish.commands, vec!["wwwdl done".to_owned()]);
    assert!(driver.complete);
    assert_eq!(
        std::fs::read(home.join("legacy/legacy_v2.84.0.pk3")).unwrap(),
        good_payload
    );
    server.join().unwrap();
    driver.cancel();
    let _ = std::fs::remove_dir_all(&home);
}
