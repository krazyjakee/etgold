use super::*;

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
