//! Release discovery, verified downloads and the full update session against a local mock
//! HTTP server (`std::net::TcpListener`). Nothing here reaches the public network.
use etgold_update::{
    CANCELLED, CHECKSUMS_ASSET, Environment, Install, Limits, Os, Phase, Platform, Releases,
    Target, Updater, Version, sha256_hex,
};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const LINUX: Platform = Platform {
    os: Os::Linux,
    arch: "x86_64",
};
const WINDOWS: Platform = Platform {
    os: Os::Windows,
    arch: "x86_64",
};

/// One canned response: path, status, extra headers, body.
type Route = (String, u16, String, Vec<u8>);

/// Serve `routes` over plain HTTP on a free loopback port; unknown paths are `404`.
fn serve(routes: Vec<Route>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            let mut reader = BufReader::new(clone);
            let mut request = String::new();
            if reader.read_line(&mut request).is_err() {
                continue;
            }
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                line.clear();
            }
            let path = request.split(' ').nth(1).unwrap_or("").to_owned();
            let (status, headers, body) = routes
                .iter()
                .find(|(route, ..)| *route == path)
                .map(|(_, status, headers, body)| (*status, headers.clone(), body.clone()))
                .unwrap_or((404, String::new(), Vec::new()));
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    origin
}

fn temp(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("etgold-update-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn tar_gz(files: &[(&str, u32, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (path, mode, data) in files {
        let mut header = [0u8; 512];
        header[..path.len()].copy_from_slice(path.as_bytes());
        header[100..108].copy_from_slice(format!("{mode:07o}\0").as_bytes());
        header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        tar.extend_from_slice(&header);
        tar.extend_from_slice(data);
        tar.resize(tar.len().div_ceil(512) * 512, 0);
    }
    tar.extend_from_slice(&[0; 1024]);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

fn redirect_to(location: &str) -> Route {
    (
        "/o/r/releases/latest".to_owned(),
        302,
        format!("Location: {location}\r\n"),
        Vec::new(),
    )
}

fn download(version: &str, asset: &str, body: Vec<u8>) -> Route {
    (
        format!("/o/r/releases/download/v{version}/{asset}"),
        200,
        String::new(),
        body,
    )
}

fn sums(version: &str, lines: &[(&str, &[u8])]) -> Route {
    let text: String = lines
        .iter()
        .map(|(asset, bytes)| format!("{}  {asset}\n", sha256_hex(bytes)))
        .collect();
    download(version, CHECKSUMS_ASSET, text.into_bytes())
}

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn wait_for(updater: &Updater, done: impl Fn(&Phase) -> bool) -> Phase {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let phase = updater.phase();
        if done(&phase) {
            return phase;
        }
        assert!(Instant::now() < deadline, "timed out in {phase:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn latest_reads_the_tag_redirect_and_treats_404_and_non_tags_as_none() {
    let origin = serve(vec![redirect_to(
        "https://github.com/o/r/releases/tag/v9.9.9",
    )]);
    let releases = Releases::new(&origin, "o/r", "0.1.0");
    assert_eq!(releases.latest(), Ok(Some(v("9.9.9"))));

    // Relative locations work too.
    let relative = serve(vec![redirect_to("/o/r/releases/tag/v1.2.3")]);
    assert_eq!(
        Releases::new(&relative, "o/r", "0.1.0").latest(),
        Ok(Some(v("1.2.3")))
    );

    // No release yet (or a private repository): 404, a redirect to the release list, or a
    // pre-release tag are all "nothing to offer", never an error.
    let missing = serve(Vec::new());
    assert_eq!(Releases::new(&missing, "o/r", "0.1.0").latest(), Ok(None));
    let listing = serve(vec![redirect_to("https://github.com/o/r/releases")]);
    assert_eq!(Releases::new(&listing, "o/r", "0.1.0").latest(), Ok(None));
    let pre = serve(vec![redirect_to(
        "https://github.com/o/r/releases/tag/v2.0.0-rc1",
    )]);
    assert_eq!(Releases::new(&pre, "o/r", "0.1.0").latest(), Ok(None));

    // Server errors are reported.
    let broken = serve(vec![(
        "/o/r/releases/latest".to_owned(),
        500,
        String::new(),
        Vec::new(),
    )]);
    assert!(Releases::new(&broken, "o/r", "0.1.0").latest().is_err());

    // Offline: nothing listens on the port any more.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    assert!(Releases::new(&closed, "o/r", "0.1.0").latest().is_err());
}

#[test]
fn downloads_are_verified_against_sha256sums_before_unpacking() {
    let archive = tar_gz(&[("etgold-linux-x86_64/etgold", 0o755, b"new client")]);
    let asset = LINUX.archive_asset();
    let origin = serve(vec![
        download("9.9.9", &asset, archive.clone()),
        sums(
            "9.9.9",
            &[
                ("other.zip", b"x".as_slice()),
                (asset.as_str(), archive.as_slice()),
            ],
        ),
    ]);
    let releases = Releases::new(&origin, "o/r", "0.1.0").with_platform(Some(LINUX));
    let cancel = AtomicBool::new(false);
    let mut seen = 0;
    let entries = releases
        .download_archive(
            v("9.9.9"),
            &mut |done, total| {
                seen = done;
                assert_eq!(total, Some(archive.len() as u64));
            },
            &cancel,
        )
        .unwrap();
    assert_eq!(seen, archive.len() as u64);
    assert_eq!(entries[0].path, "etgold-linux-x86_64/etgold");
    assert_eq!(entries[0].data, b"new client");

    // A tampered archive is refused before anything is unpacked.
    let tampered = serve(vec![
        download("9.9.9", &asset, b"tampered".to_vec()),
        sums("9.9.9", &[(asset.as_str(), archive.as_slice())]),
    ]);
    let error = Releases::new(&tampered, "o/r", "0.1.0")
        .with_platform(Some(LINUX))
        .download_archive(v("9.9.9"), &mut |_, _| {}, &cancel)
        .unwrap_err();
    assert!(error.contains("SHA-256"), "{error}");

    // No SHA256SUMS.txt, or one that does not list the asset: refused.
    let unsigned = serve(vec![download("9.9.9", &asset, archive.clone())]);
    assert!(
        Releases::new(&unsigned, "o/r", "0.1.0")
            .with_platform(Some(LINUX))
            .download_archive(v("9.9.9"), &mut |_, _| {}, &cancel)
            .is_err()
    );
    let unlisted = serve(vec![
        download("9.9.9", &asset, archive.clone()),
        sums("9.9.9", &[("other.tgz", archive.as_slice())]),
    ]);
    let error = Releases::new(&unlisted, "o/r", "0.1.0")
        .with_platform(Some(LINUX))
        .download_archive(v("9.9.9"), &mut |_, _| {}, &cancel)
        .unwrap_err();
    assert!(error.contains("does not list"), "{error}");

    // A missing asset (404) is an error, not an empty install.
    let gone = serve(vec![sums("9.9.9", &[(asset.as_str(), archive.as_slice())])]);
    assert!(
        Releases::new(&gone, "o/r", "0.1.0")
            .with_platform(Some(LINUX))
            .download_archive(v("9.9.9"), &mut |_, _| {}, &cancel)
            .is_err()
    );

    // Cancelled downloads stop.
    let cancelled = AtomicBool::new(true);
    let error = releases
        .download_archive(v("9.9.9"), &mut |_, _| {}, &cancelled)
        .unwrap_err();
    assert_eq!(error, CANCELLED);
}

#[test]
fn size_limits_and_unsafe_archives_are_refused() {
    let big = vec![0u8; 64 * 1024];
    let archive = tar_gz(&[("etgold", 0o755, &big)]);
    let asset = LINUX.archive_asset();
    let origin = serve(vec![
        download("1.0.0", &asset, archive.clone()),
        sums("1.0.0", &[(asset.as_str(), archive.as_slice())]),
    ]);
    let cancel = AtomicBool::new(false);
    let tiny_download = Limits {
        max_archive_bytes: 16,
        ..Limits::default()
    };
    let error = Releases::new(&origin, "o/r", "0.1.0")
        .with_platform(Some(LINUX))
        .with_limits(tiny_download)
        .download_archive(v("1.0.0"), &mut |_, _| {}, &cancel)
        .unwrap_err();
    assert!(error.contains("limit"), "{error}");
    let tiny_unpack = Limits {
        max_unpacked_bytes: 1024,
        ..Limits::default()
    };
    assert!(
        Releases::new(&origin, "o/r", "0.1.0")
            .with_platform(Some(LINUX))
            .with_limits(tiny_unpack)
            .download_archive(v("1.0.0"), &mut |_, _| {}, &cancel)
            .is_err()
    );

    // A correctly checksummed archive that escapes its folder is still refused.
    let evil = tar_gz(&[("../../etc/evil", 0o644, b"x")]);
    let traversal = serve(vec![
        download("1.0.0", &asset, evil.clone()),
        sums("1.0.0", &[(asset.as_str(), evil.as_slice())]),
    ]);
    let error = Releases::new(&traversal, "o/r", "0.1.0")
        .with_platform(Some(LINUX))
        .download_archive(v("1.0.0"), &mut |_, _| {}, &cancel)
        .unwrap_err();
    assert!(error.contains("unsafe path"), "{error}");
}

#[test]
fn windows_installers_are_verified_and_saved_as_fresh_files() {
    let setup = b"MZ fake installer".to_vec();
    let asset = WINDOWS.installer_asset().unwrap();
    let origin = serve(vec![
        download("2.0.0", &asset, setup.clone()),
        sums("2.0.0", &[(asset.as_str(), setup.as_slice())]),
    ]);
    let folder = temp("installer");
    let cancel = AtomicBool::new(false);
    let releases = Releases::new(&origin, "o/r", "0.1.0").with_platform(Some(WINDOWS));
    let path = releases
        .download_installer_to(&folder, v("2.0.0"), &mut |_, _| {}, &cancel)
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), setup);
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("etgold-update-2.0.0-"), "{name}");
    assert!(name.ends_with("-setup.exe"), "{name}");

    // Linux has no installer.
    assert!(
        Releases::new(&origin, "o/r", "0.1.0")
            .with_platform(Some(LINUX))
            .download_installer_to(&folder, v("2.0.0"), &mut |_, _| {}, &cancel)
            .is_err()
    );
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_session_checks_downloads_and_swaps_a_portable_install() {
    let folder = temp("session");
    let exe = folder.join("etgold");
    std::fs::write(&exe, "0.1.0").unwrap();
    std::fs::write(folder.join("CHANGELOG.md"), "old").unwrap();
    // A player's data beside a portable install is never touched.
    std::fs::create_dir_all(folder.join("etmain")).unwrap();
    std::fs::write(folder.join("etmain/etconfig.cfg"), "seta name player").unwrap();

    let archive = tar_gz(&[
        ("etgold-linux-x86_64/etgold", 0o755, b"9.9.9"),
        ("etgold-linux-x86_64/CHANGELOG.md", 0o644, b"new"),
    ]);
    let asset = LINUX.archive_asset();
    let origin = serve(vec![
        redirect_to("https://github.com/o/r/releases/tag/v9.9.9"),
        download("9.9.9", &asset, archive.clone()),
        sums("9.9.9", &[(asset.as_str(), archive.as_slice())]),
    ]);
    let environment = Environment {
        platform: Some(LINUX),
        ..Environment::default()
    };
    let releases = Releases::new(&origin, "o/r", "0.1.0").with_platform(Some(LINUX));
    let updater = Updater::new(releases, "0.1.0").with_install_context(exe.clone(), environment);

    assert!(updater.check());
    let phase = wait_for(&updater, |phase| !phase.is_busy());
    assert_eq!(
        phase,
        Phase::Available {
            version: v("9.9.9"),
            install: Install::InPlace(Target::Portable(exe.clone())),
        }
    );
    assert_eq!(
        updater.release_page(),
        format!("{origin}/o/r/releases/tag/v9.9.9")
    );
    assert!(updater.download());
    let phase = wait_for(&updater, |phase| !phase.is_busy());
    assert_eq!(
        phase,
        Phase::ReadyToRestart {
            version: v("9.9.9"),
            exe: exe.clone(),
        }
    );
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "9.9.9");
    assert_eq!(
        std::fs::read_to_string(folder.join("CHANGELOG.md")).unwrap(),
        "new"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("etmain/etconfig.cfg")).unwrap(),
        "seta name player"
    );
    // An applied update waits for its restart: no new check starts.
    assert!(!updater.check());
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_session_reports_up_to_date_failures_and_manual_installs() {
    // Up to date.
    let same = serve(vec![redirect_to(
        "https://github.com/o/r/releases/tag/v0.1.0",
    )]);
    let updater = Updater::new(Releases::new(&same, "o/r", "0.1.0"), "0.1.0");
    assert!(updater.check());
    assert_eq!(
        wait_for(&updater, |phase| !phase.is_busy()),
        Phase::UpToDate(Some(v("0.1.0")))
    );

    // Nothing published yet.
    let empty = serve(Vec::new());
    let updater = Updater::new(Releases::new(&empty, "o/r", "0.1.0"), "0.1.0");
    assert!(updater.check());
    assert_eq!(
        wait_for(&updater, |phase| !phase.is_busy()),
        Phase::UpToDate(None)
    );

    // A managed install is offered the release page only, and never downloads.
    let newer = serve(vec![redirect_to(
        "https://github.com/o/r/releases/tag/v1.0.0",
    )]);
    let environment = Environment {
        platform: Some(LINUX),
        ..Environment::default()
    };
    let updater = Updater::new(Releases::new(&newer, "o/r", "0.1.0"), "0.1.0")
        .with_install_context(PathBuf::from("/usr/bin/etgold"), environment);
    assert!(updater.check());
    let phase = wait_for(&updater, |phase| !phase.is_busy());
    assert!(
        matches!(
            &phase,
            Phase::Available {
                install: Install::Manual(_),
                ..
            }
        ),
        "{phase:?}"
    );
    assert!(!updater.download());

    // A verified download that fails (here: the asset is missing) can be retried.
    let folder = temp("session-failure");
    let exe = folder.join("etgold");
    std::fs::write(&exe, "old").unwrap();
    let environment = Environment {
        platform: Some(LINUX),
        ..Environment::default()
    };
    let updater = Updater::new(
        Releases::new(&newer, "o/r", "0.1.0").with_platform(Some(LINUX)),
        "0.1.0",
    )
    .with_install_context(exe.clone(), environment);
    assert!(updater.check());
    wait_for(&updater, |phase| !phase.is_busy());
    assert!(updater.download());
    let phase = wait_for(&updater, |phase| !phase.is_busy());
    assert!(matches!(phase, Phase::Failed { .. }), "{phase:?}");
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
    assert!(updater.download(), "a failed update can be retried");
    wait_for(&updater, |phase| !phase.is_busy());
    assert!(updater.finish().is_err(), "nothing is ready to finish");
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn control_chars_and_non_loopback_http_are_refused() {
    for bad in [
        "https://github.com/o/r\r\n",
        "https://github.com/o/r\x00",
        "https://github.com/o\n/r",
        "https://github.com/o/r\x7f",
    ] {
        assert!(Releases::from_url(bad, "0.1.0").is_err(), "{bad:?}");
    }

    // Non-loopback plain HTTP is rejected by the transport's `https_only(true)` policy
    // before any network connection is attempted.
    let err = Releases::new("http://192.0.2.1:8080", "o/r", "0.1.0")
        .latest()
        .unwrap_err();
    assert!(err.to_ascii_lowercase().contains("https"), "{err}");
}
