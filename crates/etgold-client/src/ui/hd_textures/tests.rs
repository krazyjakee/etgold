use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::state::{PACK_DIR_NAME, PAK_FILENAME, PBR_PACK_DIR_NAME, parse_release_inputs};
use super::*;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempHome(PathBuf);

impl TempHome {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "etgold-hd-pbr-ui-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp home");
        Self(path)
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cosmetic_pbr_pack_discovery_includes_enabled_hd_pack_and_manual_pbr_overrides() {
    let home = TempHome::new("discovery");
    let hd_root = home.0.join("etgold-packs").join(PACK_DIR_NAME);
    let hd_pak = hd_root.join("installed").join(PAK_FILENAME);
    fs::create_dir_all(hd_pak.parent().expect("parent")).expect("mkdir");
    fs::write(&hd_pak, b"PK\x03\x04hd").expect("write hd pak");

    // Disabled unified HD+PBR pack is not discovered until enabled.
    assert!(cosmetic_pbr_pack_paks(&home.0).is_empty());

    fs::write(hd_root.join("enabled"), b"").expect("enable hd");
    assert_eq!(cosmetic_pbr_pack_paks(&home.0), vec![hd_pak.clone()]);

    // Manual override `.pk3`s under `etgold-pbr/installed/` take precedence over the unified pack.
    let pbr_root = home.0.join("etgold-packs").join(PBR_PACK_DIR_NAME);
    let pbr_pak = pbr_root.join("installed").join("z_etgold_pbr_v1.pk3");
    fs::create_dir_all(pbr_pak.parent().expect("parent")).expect("mkdir");
    fs::write(&pbr_pak, b"PK\x03\x04pbr").expect("write pbr pak");
    assert_eq!(
        cosmetic_pbr_pack_paks(&home.0),
        vec![pbr_pak, hd_pak.clone()]
    );

    // A `disabled` marker silences manual `etgold-pbr` overrides while keeping unified `etgold-hd`.
    fs::write(pbr_root.join("disabled"), b"").expect("disable pbr");
    assert_eq!(cosmetic_pbr_pack_paks(&home.0), vec![hd_pak]);
}

#[test]
fn hd_pack_enable_before_install_fails_cleanly() {
    let home = TempHome::new("missing-enable");
    assert_eq!(pack_status(&home.0), PackStatus::Missing);
    let err = PackEdit::Enable
        .apply(&home.0)
        .expect_err("cannot enable uninstalled pack");
    assert!(err.to_string().contains("installed first"));
}

#[test]
fn release_input_parser_validates_url_size_sha256_and_local_http() {
    let valid_sha = "ABCDEF0123456789".repeat(4);
    let parsed = parse_release_inputs(
        Some("http://127.0.0.1:8080/z_etgold_hd_v1.pk3"),
        Some("4096"),
        Some(&valid_sha),
        None,
        None,
    )
    .expect("valid local release");
    assert_eq!(parsed.0.bytes, 4096);
    assert_eq!(parsed.0.sha256, valid_sha.to_ascii_lowercase());
    assert!(parsed.1);

    assert!(
        parse_release_inputs(Some("  "), Some("4096"), Some(&valid_sha), None, None).is_none()
    );
    assert!(
        parse_release_inputs(
            Some("https://mirror.etgold.app/hd.pk3"),
            Some("0"),
            Some(&valid_sha),
            None,
            None,
        )
        .is_none()
    );
    assert!(
        parse_release_inputs(
            Some("https://mirror.etgold.app/hd.pk3"),
            Some("4096"),
            Some("not-hex"),
            None,
            None,
        )
        .is_none()
    );
}

#[test]
fn hosted_pack_versions_keep_distinct_urls() {
    let legacy = "9acb4de2bf15e0657584c0c2ad85850ded9ac430f28e8f5f2689edef8c55937b";
    let next = "ab".repeat(32);
    let url = |hash: &str| {
        parse_release_inputs(None, None, None, Some(123), Some(hash))
            .expect("hosted release")
            .0
            .url
    };
    assert_eq!(
        url(legacy),
        "https://mirror.etgold.app/packs/z_etgold_hd_v1.pk3"
    );
    assert_eq!(
        url(&next),
        format!("https://mirror.etgold.app/packs/{next}/{PAK_FILENAME}")
    );
}

#[test]
fn mirror_version_mismatch_is_distinct_from_a_short_stream() {
    use std::io::ErrorKind;
    use std::sync::atomic::AtomicBool;

    let expected = 540_418_257;
    let mismatch = installer::check_pack_length(Some(344_220_801), expected).unwrap_err();
    assert_eq!(mismatch.kind(), ErrorKind::InvalidData);
    assert!(installer::check_pack_length(Some(expected), expected).is_ok());
    assert!(installer::check_pack_length(None, expected).is_ok());

    let home = TempHome::new("short-stream");
    let short = installer::copy_exact(
        &b"abc"[..],
        &home.0.join(PAK_FILENAME),
        4,
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(short.kind(), ErrorKind::UnexpectedEof);
    assert!(short.to_string().contains("3 of 4 bytes"));
}
