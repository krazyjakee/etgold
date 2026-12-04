use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::state::{
    PBR_PACK_DIR_NAME, PBR_PAK_FILENAME, PackRelease, PbrPackConfig, parse_release_inputs,
};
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
fn pbr_pack_config_degrades_gracefully_without_mirror_url() {
    let home = TempHome::new("unconfigured");
    let cfg = PbrPackConfig::default();
    assert!(!cfg.is_configured());
    assert_eq!(cfg.dir_name, PBR_PACK_DIR_NAME);
    assert_eq!(cfg.pak_filename, PBR_PAK_FILENAME);
    assert_eq!(cfg.status(&home.0), PackStatus::Missing);
    assert!(!cfg.has_outdated_installed_pak(&home.0));

    // Attempting to start an install without a mirror URL records a clear error without
    // spawning threads or panicking.
    let mut state = HdTextures::default();
    if !PbrPackConfig::from_env().is_configured() {
        state.start_pbr_install(&home.0);
        assert!(state.pbr.error.is_some());
        assert!(!state.pbr.is_busy());
    }
}

#[test]
fn pbr_pack_toggle_and_remove_update_status_and_cosmetic_discovery() {
    let home = TempHome::new("toggle");
    let cfg = PbrPackConfig::default();
    let pak_path = home
        .0
        .join("etgold-packs")
        .join(PBR_PACK_DIR_NAME)
        .join("installed")
        .join(PBR_PAK_FILENAME);
    fs::create_dir_all(pak_path.parent().expect("parent")).expect("mkdir");
    fs::write(&pak_path, b"PK\x03\x04dummy").expect("write pak");

    assert_eq!(cfg.status(&home.0), PackStatus::Enabled);
    assert_eq!(cosmetic_pbr_pack_paks(&home.0), vec![pak_path.clone()]);

    cfg.apply_edit(&home.0, PackEdit::Disable)
        .expect("disable pbr");
    assert_eq!(cfg.status(&home.0), PackStatus::Disabled);
    assert!(cosmetic_pbr_pack_paks(&home.0).is_empty());
    assert!(pak_path.is_file());

    cfg.apply_edit(&home.0, PackEdit::Enable)
        .expect("enable pbr");
    assert_eq!(cfg.status(&home.0), PackStatus::Enabled);
    assert_eq!(cosmetic_pbr_pack_paks(&home.0), vec![pak_path.clone()]);

    cfg.apply_edit(&home.0, PackEdit::Remove)
        .expect("remove pbr");
    assert_eq!(cfg.status(&home.0), PackStatus::Missing);
    assert!(cosmetic_pbr_pack_paks(&home.0).is_empty());
    assert!(!pak_path.exists());
}

#[test]
fn pbr_pack_status_detects_outdated_or_size_mismatched_pak() {
    let home = TempHome::new("outdated");
    let cfg = PbrPackConfig::with_release(
        Some(PackRelease {
            url: "https://mirror.etgold.app/packs/z_etgold_pbr_v1.pk3".to_owned(),
            bytes: 64,
            sha256: "a".repeat(64),
        }),
        false,
    );
    assert!(cfg.is_configured());

    let pak_path = home
        .0
        .join("etgold-packs")
        .join(PBR_PACK_DIR_NAME)
        .join("installed")
        .join(PBR_PAK_FILENAME);
    fs::create_dir_all(pak_path.parent().expect("parent")).expect("mkdir");
    fs::write(&pak_path, vec![1u8; 16]).expect("write mismatched pak");

    assert_eq!(cfg.status(&home.0), PackStatus::Incomplete);
    assert!(cfg.has_outdated_installed_pak(&home.0));

    fs::write(&pak_path, vec![1u8; 64]).expect("write matching pak");
    assert_eq!(cfg.status(&home.0), PackStatus::Enabled);
    assert!(!cfg.has_outdated_installed_pak(&home.0));
}

#[test]
fn pbr_pack_enable_before_install_fails_cleanly() {
    let home = TempHome::new("missing-enable");
    let cfg = PbrPackConfig::default();
    let err = cfg
        .apply_edit(&home.0, PackEdit::Enable)
        .expect_err("cannot enable uninstalled PBR pack");
    assert!(err.to_string().contains("installed first"));
}

#[test]
fn release_input_parser_validates_url_size_sha256_and_local_http() {
    let valid_sha = "ABCDEF0123456789".repeat(4);
    let parsed = parse_release_inputs(
        Some("http://127.0.0.1:8080/z_etgold_pbr_v1.pk3"),
        Some("4096"),
        Some(&valid_sha),
        None,
        None,
        None,
    )
    .expect("valid local release");
    assert_eq!(parsed.0.bytes, 4096);
    assert_eq!(parsed.0.sha256, valid_sha.to_ascii_lowercase());
    assert!(parsed.1);

    assert!(
        parse_release_inputs(Some("  "), Some("4096"), Some(&valid_sha), None, None, None)
            .is_none()
    );
    assert!(
        parse_release_inputs(
            Some("https://mirror.etgold.app/pbr.pk3"),
            Some("0"),
            Some(&valid_sha),
            None,
            None,
            None,
        )
        .is_none()
    );
    assert!(
        parse_release_inputs(
            Some("https://mirror.etgold.app/pbr.pk3"),
            Some("4096"),
            Some("not-hex"),
            None,
            None,
            None,
        )
        .is_none()
    );
}
