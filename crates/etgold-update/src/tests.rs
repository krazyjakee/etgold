//! Offline unit tests: versions, checksums, archives, planning, swaps and cleanup. The mock-HTTP
//! release flows live in `tests/releases.rs`.
use super::*;
use crate::install::{Environment, Install, Target, install_with, swap};
use std::io::Write;

const LINUX: Platform = Platform {
    os: Os::Linux,
    arch: "x86_64",
};
const WINDOWS: Platform = Platform {
    os: Os::Windows,
    arch: "x86_64",
};
const MACOS: Platform = Platform {
    os: Os::MacOs,
    arch: "aarch64",
};

fn temp(name: &str) -> PathBuf {
    let path =
        std::env::temp_dir().join(format!("etgold-update-unit-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn env(platform: Platform) -> Environment {
    Environment {
        platform: Some(platform),
        ..Environment::default()
    }
}

/// A gzipped tar of `(path, type, mode, data)` records.
fn tar_records(records: &[(&str, u8, u32, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (path, kind, mode, data) in records {
        let mut header = [0u8; 512];
        header[..path.len()].copy_from_slice(path.as_bytes());
        header[100..108].copy_from_slice(format!("{mode:07o}\0").as_bytes());
        header[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        header[156] = *kind;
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

fn tar_gz(files: &[(&str, u32, &[u8])]) -> Vec<u8> {
    let records: Vec<_> = files
        .iter()
        .map(|(path, mode, data)| (*path, b'0', *mode, *data))
        .collect();
    tar_records(&records)
}

fn zip_of(files: &[(&str, u32, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (path, mode, data) in files {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(*mode);
        writer.start_file(*path, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn entries(files: &[(&str, u32, &[u8])]) -> Vec<Entry> {
    files
        .iter()
        .map(|(path, mode, data)| Entry {
            path: (*path).to_owned(),
            mode: *mode,
            data: data.to_vec(),
        })
        .collect()
}

#[test]
fn versions_parse_strictly_and_order_numerically() {
    let v = |text| Version::parse(text).unwrap();
    assert_eq!(v("v0.1.3"), v("0.1.3"));
    assert!(v("0.1.10") > v("0.1.9"));
    assert!(v("1.0.0") > v("0.99.99"));
    assert_eq!(v("0.1.3").to_string(), "0.1.3");
    for bad in [
        "",
        "0.1",
        "0.1.3.4",
        "0.1.3-rc1",
        "0.1.3+build",
        "0.01.3",
        "a.b.c",
        "0..3",
        "V1.0.0",
    ] {
        assert_eq!(Version::parse(bad), None, "{bad}");
    }
}

#[test]
fn release_tag_redirects_name_versions() {
    assert_eq!(
        tag_version("https://github.com/o/r/releases/tag/v9.9.9"),
        Version::parse("9.9.9")
    );
    assert_eq!(
        tag_version("/o/r/releases/tag/v1.2.3?x=1"),
        Version::parse("1.2.3")
    );
    assert_eq!(tag_version("https://github.com/o/r/releases"), None);
    assert_eq!(
        tag_version("https://github.com/o/r/releases/tag/v1.0.0-rc1"),
        None
    );
    assert_eq!(tag_version("https://github.com/login"), None);
}

#[test]
fn repository_urls_split_into_origin_and_repository() {
    let github = Releases::from_url("https://github.com/krazyjakee/etgold/", "0.1.0").unwrap();
    assert_eq!(github, Releases::github("0.1.0"));
    assert_eq!(github.repository_url(), DEFAULT_REPOSITORY_URL);
    assert_eq!(
        github.page(Version::parse("1.2.3").unwrap()),
        "https://github.com/krazyjakee/etgold/releases/tag/v1.2.3"
    );
    let gitea = Releases::from_url("http://10.0.0.2:3030/owner/repo", "0.1.0").unwrap();
    assert_eq!(
        gitea.latest_page(),
        "http://10.0.0.2:3030/owner/repo/releases/latest"
    );
    let prefixed = Releases::from_url("http://127.0.0.1:9/git/o/r", "0.1.0").unwrap();
    assert_eq!(
        prefixed.asset_url(Version::parse("1.0.0").unwrap(), CHECKSUMS_ASSET),
        "http://127.0.0.1:9/git/o/r/releases/download/v1.0.0/SHA256SUMS.txt"
    );
    for bad in [
        "",
        "github.com/o/r",
        "ftp://github.com/o/r",
        "https://github.com/o",
        "https://github.com/o/r?x",
        "https://github.com//r",
        "https://github.com/o/..",
    ] {
        assert!(Releases::from_url(bad, "0.1.0").is_err(), "{bad}");
    }
}

#[test]
fn checksum_manifests_are_parsed_strictly() {
    let hash = "3107faf8e75076b4d21ca2e5632690fe8864e3998f1237810ca913b9b7351951";
    let other = "a".repeat(64);
    let sums = format!(
        "{other}  etgold-windows-x86_64.zip\n{hash}  etgold-linux-x86_64.tgz\n{other} *setup.exe\n"
    );
    assert_eq!(
        parse_checksums(sums.as_bytes(), "etgold-linux-x86_64.tgz").unwrap(),
        hash
    );
    assert_eq!(
        parse_checksums(sums.as_bytes(), "setup.exe").unwrap(),
        other
    );
    assert!(parse_checksums(sums.as_bytes(), "etgold-macos-aarch64.zip").is_err());
    assert!(parse_checksums(b"nonsense", "x").is_err());
    assert!(parse_checksums(b"abc  x\n", "x").is_err(), "short hash");
    let twice = format!("{hash}  x\n{other}  x\n");
    assert!(parse_checksums(twice.as_bytes(), "x").is_err());
    let upper = format!("{}  x\r\n", hash.to_uppercase());
    assert_eq!(parse_checksums(upper.as_bytes(), "x").unwrap(), hash);
}

#[test]
fn platforms_name_their_release_assets() {
    assert_eq!(LINUX.archive_asset(), "etgold-linux-x86_64.tgz");
    assert_eq!(WINDOWS.archive_asset(), "etgold-windows-x86_64.zip");
    assert_eq!(
        WINDOWS.installer_asset().as_deref(),
        Some("etgold-windows-x86_64-setup.exe")
    );
    assert_eq!(MACOS.archive_asset(), "etgold-macos-aarch64.zip");
    assert_eq!(MACOS.installer_asset(), None);
    assert!(
        !Platform {
            os: Os::Windows,
            arch: "aarch64"
        }
        .supported()
    );
}

#[test]
fn reads_release_tar_and_zip_archives() {
    let limits = Limits::default();
    let tar = archive::tar_gz(
        &tar_records(&[
            ("etgold-linux-x86_64/", b'5', 0o755, b""),
            ("etgold-linux-x86_64/etgold", b'0', 0o755, b"binary"),
            ("etgold-linux-x86_64/docs/manual.html", b'0', 0o644, b"doc"),
        ]),
        &limits,
    )
    .unwrap();
    assert_eq!(tar.len(), 2);
    assert_eq!(
        (tar[0].path.as_str(), tar[0].mode),
        ("etgold-linux-x86_64/etgold", 0o755)
    );
    assert_eq!(tar[1].data, b"doc");

    let zip = archive::zip(
        &zip_of(&[
            ("ETGold.app/Contents/MacOS/etgold", 0o755, b"binary"),
            ("ETGold.app/Contents/Info.plist", 0o644, b"plist"),
        ]),
        &limits,
    )
    .unwrap();
    assert_eq!(zip[0].path, "ETGold.app/Contents/MacOS/etgold");
    assert_eq!(zip[0].mode, 0o755);
    assert_eq!(zip[0].data, b"binary");
    assert_eq!(zip[1].data, b"plist");
}

#[test]
fn long_tar_names_are_applied() {
    let long = format!("etgold/{}", "b".repeat(120));
    let tar = archive::tar_gz(
        &tar_records(&[
            ("././@LongLink", b'L', 0o644, long.as_bytes()),
            ("truncated", b'0', 0o600, b"x"),
        ]),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(tar[0].path, long);
    assert_eq!(tar[0].mode, 0o600);

    // A pax `path=` record names the following entry too.
    let body = format!(" path={long}\n");
    let mut length = body.len() + 1;
    while length.to_string().len() + body.len() != length {
        length += 1;
    }
    let record = format!("{length}{body}");
    let tar = archive::tar_gz(
        &tar_records(&[
            ("PaxHeader", b'x', 0o644, record.as_bytes()),
            ("truncated", b'0', 0o644, b"y"),
        ]),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(tar[0].path, long);
    assert_eq!(tar[0].data, b"y");
}

#[test]
fn refuses_unsafe_archives() {
    let limits = Limits::default();
    for path in [
        "../evil",
        "/etc/passwd",
        "a/../../b",
        "a\\b",
        "C:/x",
        "./a",
        "a//b",
    ] {
        assert!(
            archive::tar_gz(&tar_gz(&[(path, 0o644, b"x")]), &limits).is_err(),
            "{path}"
        );
        assert!(
            archive::zip(&zip_of(&[(path, 0o644, b"x")]), &limits).is_err(),
            "{path}"
        );
    }
    // Links are never written.
    for kind in *b"12346" {
        let records = tar_records(&[("etgold", kind, 0o777, b"")]);
        assert!(archive::tar_gz(&records, &limits).is_err(), "{kind}");
    }
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer
        .add_symlink(
            "ETGold.app/Contents/MacOS/etgold",
            "/bin/sh",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    let link = writer.finish().unwrap().into_inner();
    assert!(archive::zip(&link, &limits).is_err());
    // Duplicates, garbage and truncation.
    let duplicated = tar_gz(&[("a", 0o644, b"1"), ("a", 0o644, b"2")]);
    assert!(archive::tar_gz(&duplicated, &limits).is_err());
    assert!(archive::tar_gz(b"not gzip", &limits).is_err());
    assert!(archive::zip(b"not a zip", &limits).is_err());
    let whole = tar_gz(&[("etgold", 0o755, &[7; 4096])]);
    assert!(archive::tar_gz(&whole[..whole.len() / 2], &limits).is_err());
}

#[test]
fn archive_limits_are_enforced() {
    let small = Limits {
        max_archive_bytes: 1 << 20,
        max_unpacked_bytes: 64 * 1024,
        max_entries: 2,
    };
    let big = vec![0u8; 128 * 1024];
    assert!(archive::tar_gz(&tar_gz(&[("etgold", 0o755, &big)]), &small).is_err());
    assert!(archive::zip(&zip_of(&[("etgold.exe", 0o644, &big)]), &small).is_err());
    let three: [(&str, u32, &[u8]); 3] =
        [("a", 0o644, b"1"), ("b", 0o644, b"2"), ("c", 0o644, b"3")];
    assert!(archive::tar_gz(&tar_gz(&three), &small).is_err());
    assert!(archive::zip(&zip_of(&three), &small).is_err());
    assert!(archive::tar_gz(&tar_gz(&three[..2]), &small).is_ok());
}

#[test]
fn replaces_a_portable_binary_and_its_documents() {
    let folder = temp("portable");
    let exe = folder.join("etgold");
    std::fs::write(&exe, "old").unwrap();
    std::fs::write(folder.join("LICENSE"), "old license").unwrap();
    let release = entries(&[
        ("etgold-linux-x86_64/etgold", 0o755, b"new"),
        ("etgold-linux-x86_64/LICENSE", 0o644, b"new license"),
        ("etgold-linux-x86_64/docs/manual.html", 0o644, b"manual"),
    ]);
    assert_eq!(
        plan_in(&exe, &env(LINUX)),
        Install::InPlace(Target::Portable(exe.clone()))
    );
    install(&Target::Portable(exe.clone()), &release, LINUX).unwrap();
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    assert_eq!(
        std::fs::read_to_string(folder.join("LICENSE")).unwrap(),
        "new license"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("docs/manual.html")).unwrap(),
        "manual"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&exe).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }
    assert!(!folder.join(".etgold.new").exists());

    // A bundle, a Windows archive or player data never land on a Linux portable binary.
    for wrong in [
        entries(&[("ETGold.app/Contents/MacOS/etgold", 0o755, b"x")]),
        entries(&[("etgold.exe", 0o755, b"x")]),
        entries(&[("etgold", 0o755, b"x"), ("etmain/pak0.pk3", 0o644, b"x")]),
        entries(&[("etgold", 0o755, b"x"), ("etconfig.cfg", 0o644, b"x")]),
        entries(&[("etgold", 0o755, b"")]),
    ] {
        assert!(install(&Target::Portable(exe.clone()), &wrong, LINUX).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    }
    assert!(!folder.join("etmain").exists());
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn windows_swap_keeps_the_old_exe_and_rolls_back_on_failure() {
    let folder = temp("windows-swap");
    let exe = folder.join("etgold.exe");
    std::fs::write(&exe, "old").unwrap();
    let release = entries(&[("etgold.exe", 0o644, b"new"), ("README.md", 0o644, b"r")]);
    install(&Target::Portable(exe.clone()), &release, WINDOWS).unwrap();
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    assert_eq!(
        std::fs::read_to_string(folder.join("etgold.exe.old")).unwrap(),
        "old"
    );

    // The staged binary vanished: the running exe is put back.
    let missing = folder.join(".etgold.exe.new");
    assert!(swap(&exe, &missing, Os::Windows).is_err());
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");

    // The next launch removes the leftovers.
    std::fs::write(folder.join("etgold.exe.old"), "old").unwrap();
    std::fs::write(&missing, "stale").unwrap();
    let installers = temp("windows-swap-temp");
    std::fs::write(installers.join("etgold-update-9.9.9-1-setup.exe"), "setup").unwrap();
    std::fs::write(installers.join("unrelated-setup.exe"), "keep").unwrap();
    assert_eq!(clean_previous_in(&exe, &installers), 3);
    assert!(!folder.join("etgold.exe.old").exists());
    assert!(!missing.exists());
    assert!(installers.join("unrelated-setup.exe").exists());
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    std::fs::remove_dir_all(folder).unwrap();
    std::fs::remove_dir_all(installers).unwrap();
}

#[test]
fn swaps_a_whole_app_bundle_and_rolls_back_on_a_bad_signature() {
    let folder = temp("bundle");
    let app = folder.join("ETGold.app");
    let exe = app.join("Contents/MacOS/etgold");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "old").unwrap();
    std::fs::write(app.join("Contents/Info.plist"), "old plist").unwrap();
    std::fs::write(app.join("Contents/obsolete"), "old").unwrap();
    assert_eq!(
        plan_in(&exe, &env(MACOS)),
        Install::InPlace(Target::Bundle(app.clone()))
    );
    let release = entries(&[
        ("ETGold.app/Contents/Info.plist", 0o644, b"plist"),
        ("ETGold.app/Contents/MacOS/etgold", 0o755, b"new"),
        (
            "ETGold.app/Contents/_CodeSignature/CodeResources",
            0o644,
            b"seal",
        ),
    ]);

    // A bundle whose signature fails verification never replaces the installed one.
    let refused = install_with(&Target::Bundle(app.clone()), &release, MACOS, &|_| {
        Err("bad signature".to_owned())
    });
    assert_eq!(refused, Err("bad signature".to_owned()));
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
    assert_eq!(
        std::fs::read_dir(&folder).unwrap().count(),
        1,
        "staging removed"
    );

    let verified = std::cell::RefCell::new(Vec::new());
    install_with(&Target::Bundle(app.clone()), &release, MACOS, &|staged| {
        verified.borrow_mut().push(staged.to_path_buf());
        Ok(())
    })
    .unwrap();
    let verified = verified.into_inner();
    assert_eq!(verified.len(), 1);
    assert!(
        verified[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(install::STAGED_APP),
        "the staged bundle is verified before the swap"
    );
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    assert_eq!(
        std::fs::read_to_string(app.join("Contents/_CodeSignature/CodeResources")).unwrap(),
        "seal"
    );
    assert!(!app.join("Contents/obsolete").exists());
    assert_eq!(
        std::fs::read_dir(&folder).unwrap().count(),
        1,
        "only the app remains"
    );

    // Missing Info.plist or a non-bundle layout is refused.
    let bare = entries(&[("ETGold.app/Contents/MacOS/etgold", 0o755, b"x")]);
    assert!(install_with(&Target::Bundle(app.clone()), &bare, MACOS, &|_| Ok(())).is_err());
    let flat = entries(&[("etgold", 0o755, b"x")]);
    assert!(install_with(&Target::Bundle(app.clone()), &flat, MACOS, &|_| Ok(())).is_err());
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");

    // Leftover staged / replaced bundles are cleaned on the next launch.
    std::fs::create_dir_all(folder.join(".etgold-update-1.app/Contents")).unwrap();
    std::fs::create_dir_all(folder.join(".etgold-old-2.app")).unwrap();
    let empty = temp("bundle-temp");
    assert_eq!(clean_previous_in(&exe, &empty), 2);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    std::fs::remove_dir_all(folder).unwrap();
    std::fs::remove_dir_all(empty).unwrap();
}

#[test]
fn user_local_installs_swap_the_binary_and_refresh_present_desktop_files() {
    let home = temp("user-local");
    let bin = home.join(".local/bin");
    let data = home.join(".local/share");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(data.join("applications")).unwrap();
    let exe = bin.join("etgold");
    std::fs::write(&exe, "old").unwrap();
    std::fs::write(data.join("applications/etgold.desktop"), "old").unwrap();
    let environment = Environment {
        platform: Some(LINUX),
        home: Some(home.clone()),
        data_home: Some(data.clone()),
        ..Environment::default()
    };
    let target = Target::UserLocal {
        exe: exe.clone(),
        data_home: data.clone(),
    };
    assert_eq!(
        plan_in(&exe, &environment),
        Install::InPlace(target.clone())
    );
    let release = entries(&[
        ("etgold-linux-x86_64/etgold", 0o755, b"new"),
        ("etgold-linux-x86_64/LICENSE", 0o644, b"license"),
        (
            "etgold-linux-x86_64/share/applications/etgold.desktop",
            0o644,
            b"[Desktop Entry]\nExec=etgold %u\n",
        ),
        (
            "etgold-linux-x86_64/share/metainfo/com.cattrall.etgold.metainfo.xml",
            0o644,
            b"<component/>",
        ),
    ]);
    install(&target, &release, LINUX).unwrap();
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    assert_eq!(
        std::fs::read_to_string(data.join("applications/etgold.desktop")).unwrap(),
        format!("[Desktop Entry]\nExec={} %u\n", exe.display())
    );
    assert!(
        !bin.join("LICENSE").exists(),
        "documents stay out of ~/.local/bin"
    );
    assert!(
        !data.join("metainfo").exists(),
        "absent integration is not added"
    );
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn plans_developer_managed_installer_and_manual_installs() {
    // Developer builds (a Cargo target folder) never replace themselves.
    let cargo = temp("cargo-target");
    std::fs::create_dir_all(cargo.join("debug")).unwrap();
    std::fs::write(cargo.join("CACHEDIR.TAG"), "Signature: 8a477f59").unwrap();
    let dev = cargo.join("debug/etgold-client");
    assert!(developer_build(&dev));
    assert!(matches!(plan_in(&dev, &env(LINUX)), Install::Manual(_)));
    std::fs::remove_dir_all(cargo).unwrap();

    // Externally managed Linux installs.
    for exe in [
        "/usr/bin/etgold",
        "/opt/etgold/etgold",
        "/nix/store/x/bin/etgold",
        "/app/bin/etgold",
        "/snap/etgold/1/etgold",
    ] {
        let Install::Manual(reason) = plan_in(Path::new(exe), &env(LINUX)) else {
            panic!("{exe} must be manual");
        };
        assert!(reason.contains("package manager"), "{reason}");
    }
    assert!(matches!(
        plan_in(Path::new("/usr/bin/etgold"), &Environment::default()),
        Install::Manual(_)
    ));

    // Inno Setup installs hand over to the new installer.
    let inno = temp("inno");
    std::fs::write(inno.join("etgold.exe"), "x").unwrap();
    std::fs::write(inno.join("unins000.exe"), "x").unwrap();
    assert_eq!(
        plan_in(&inno.join("etgold.exe"), &env(WINDOWS)),
        Install::Installer { all_users: false }
    );
    let all_users = Environment {
        platform: Some(WINDOWS),
        program_files: vec![inno.parent().unwrap().to_path_buf()],
        ..Environment::default()
    };
    assert_eq!(
        plan_in(&inno.join("etgold.exe"), &all_users),
        Install::Installer { all_users: true }
    );
    // Inno's default per-user folder counts even without the uninstaller.
    let local = temp("inno-local");
    let programs = local.join("Programs/ETGold");
    std::fs::create_dir_all(&programs).unwrap();
    let per_user = Environment {
        platform: Some(WINDOWS),
        local_app_data: Some(local.clone()),
        ..Environment::default()
    };
    assert_eq!(
        plan_in(&programs.join("etgold.exe"), &per_user),
        Install::Installer { all_users: false }
    );
    // A Windows portable folder updates in place.
    std::fs::remove_file(inno.join("unins000.exe")).unwrap();
    assert_eq!(
        plan_in(&inno.join("etgold.exe"), &env(WINDOWS)),
        Install::InPlace(Target::Portable(inno.join("etgold.exe")))
    );
    // macOS outside ETGold.app is manual.
    assert!(matches!(
        plan_in(&inno.join("etgold"), &env(MACOS)),
        Install::Manual(_)
    ));
    std::fs::remove_dir_all(inno).unwrap();
    std::fs::remove_dir_all(local).unwrap();

    assert_eq!(
        installer_args(false),
        vec![
            "/SP-",
            "/SILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
            "/CURRENTUSER"
        ]
    );
    assert_eq!(installer_args(true).last(), Some(&"/ALLUSERS"));
    if !cfg!(windows) {
        assert!(run_installer(Path::new("/nonexistent-setup.exe"), false).is_err());
    }
}

#[test]
#[cfg(unix)]
fn read_only_folders_are_manual() {
    use std::os::unix::fs::PermissionsExt;
    let folder = temp("read-only");
    let exe = folder.join("etgold");
    std::fs::write(&exe, "x").unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Root ignores permissions; only check where the folder really is read-only.
    let read_only = std::fs::write(folder.join("probe"), "x").is_err();
    let planned = plan_in(&exe, &env(LINUX));
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    if read_only {
        let Install::Manual(reason) = planned else {
            panic!("a read-only folder must be manual");
        };
        assert!(reason.contains("read-only"), "{reason}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn restart_hands_this_pid_to_the_replacement() {
    let command = restart_command(Path::new("/opt/etgold/etgold"));
    let handoff = command
        .get_envs()
        .find(|(key, _)| *key == std::ffi::OsStr::new(HANDOFF_PID_ENV))
        .and_then(|(_, value)| value)
        .and_then(|v| v.to_str())
        .map(str::to_owned);
    assert_eq!(handoff, Some(std::process::id().to_string()));
    assert_eq!(
        command.get_program(),
        std::ffi::OsStr::new("/opt/etgold/etgold")
    );
}

#[test]
fn streaming_extract_to_dir_and_install_enforce_limits_and_preserve_files() {
    let limits = Limits::default();

    // Stream-extract a .tgz to disk and install into a portable directory.
    let tar_bytes = tar_gz(&[
        ("etgold-linux-x86_64/etgold", 0o755, b"streamed-bin"),
        ("etgold-linux-x86_64/docs/readme.txt", 0o644, b"streamed-doc"),
    ]);
    let stage_tar = temp("stream-tar-stage");
    let staged = archive::extract_tar_gz_to_dir(
        std::io::Cursor::new(&tar_bytes),
        &stage_tar,
        &limits,
    )
    .unwrap();
    assert_eq!(staged.len(), 2);

    let portable = temp("stream-portable");
    let exe = portable.join("etgold");
    std::fs::write(&exe, "old").unwrap();
    install::install_extracted(&Target::Portable(exe.clone()), &stage_tar, &staged, LINUX).unwrap();
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "streamed-bin");
    assert_eq!(
        std::fs::read_to_string(portable.join("docs/readme.txt")).unwrap(),
        "streamed-doc"
    );

    // Stream-extract a .zip bundle and test signature verification rollback + success.
    let zip_bytes = zip_of(&[
        ("ETGold.app/Contents/Info.plist", 0o644, b"plist"),
        ("ETGold.app/Contents/MacOS/etgold", 0o755, b"mac-new"),
    ]);
    let stage_zip = temp("stream-zip-stage");
    let zip_staged = archive::extract_zip_to_dir(
        std::io::Cursor::new(&zip_bytes),
        &stage_zip,
        &limits,
    )
    .unwrap();
    assert_eq!(zip_staged.len(), 2);

    let bundle_dir = temp("stream-bundle");
    let app = bundle_dir.join("ETGold.app");
    let mac_exe = app.join("Contents/MacOS/etgold");
    std::fs::create_dir_all(mac_exe.parent().unwrap()).unwrap();
    std::fs::write(&mac_exe, "mac-old").unwrap();
    assert!(
        install::install_extracted_with(
            &Target::Bundle(app.clone()),
            &stage_zip,
            &zip_staged,
            MACOS,
            &|_| Err("bad sig".to_owned()),
        )
        .is_err()
    );
    assert_eq!(std::fs::read_to_string(&mac_exe).unwrap(), "mac-old");
    install::install_extracted_with(
        &Target::Bundle(app.clone()),
        &stage_zip,
        &zip_staged,
        MACOS,
        &|_| Ok(()),
    )
    .unwrap();
    assert_eq!(std::fs::read_to_string(&mac_exe).unwrap(), "mac-new");

    // Unsafe paths and oversized archives are refused before writing outside staging.
    let bad_dir = temp("stream-bad");
    let evil = tar_gz(&[("../escape", 0o644, b"x")]);
    assert!(
        archive::extract_tar_gz_to_dir(std::io::Cursor::new(&evil), &bad_dir, &limits).is_err()
    );
    let tiny = Limits {
        max_unpacked_bytes: 1024,
        ..Limits::default()
    };
    let big = vec![0u8; 4096];
    let big_tar = tar_gz(&[("etgold", 0o755, &big)]);
    assert!(
        archive::extract_tar_gz_to_dir(std::io::Cursor::new(&big_tar), &bad_dir, &tiny).is_err()
    );
    let big_zip = zip_of(&[("etgold.exe", 0o644, &big)]);
    assert!(
        archive::extract_zip_to_dir(std::io::Cursor::new(&big_zip), &bad_dir, &tiny).is_err()
    );

    let _ = std::fs::remove_dir_all(stage_tar);
    let _ = std::fs::remove_dir_all(portable);
    let _ = std::fs::remove_dir_all(stage_zip);
    let _ = std::fs::remove_dir_all(bundle_dir);
    let _ = std::fs::remove_dir_all(bad_dir);
}
