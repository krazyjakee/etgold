use super::*;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("etgold_wizard_{label}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn detect_et_data_dirs_validates_complete_and_incomplete_installs() {
    let root = unique_temp_dir("detect");
    let valid_install = root.join("etlegacy_good");
    let valid_etmain = valid_install.join("etmain");
    fs::create_dir_all(&valid_etmain).unwrap();
    fs::write(valid_etmain.join("pak0.pk3"), b"pk0").unwrap();
    fs::write(valid_etmain.join("PAK1.PK3"), b"pk1").unwrap();
    fs::write(valid_etmain.join("pak2.pk3"), b"pk2").unwrap();

    let partial_install = root.join("et_partial");
    let partial_etmain = partial_install.join("etmain");
    fs::create_dir_all(&partial_etmain).unwrap();
    fs::write(partial_etmain.join("pak0.pk3"), b"pk0").unwrap();

    let nonexistent = root.join("does_not_exist");

    let detected =
        detect_et_data_dirs(&[partial_install.clone(), nonexistent, valid_install.clone()]);
    assert_eq!(detected.len(), 2);
    assert!(detected[0].is_valid());
    assert_eq!(detected[0].base_path, valid_install);
    assert_eq!(detected[0].found_paks.len(), 3);
    assert!(detected[0].missing_paks.is_empty());

    assert!(!detected[1].is_valid());
    assert_eq!(detected[1].base_path, partial_install);
    assert_eq!(detected[1].found_paks, vec!["pak0.pk3".to_owned()]);
    assert_eq!(
        detected[1].missing_paks,
        vec!["pak1.pk3".to_owned(), "pak2.pk3".to_owned()]
    );

    let direct_etmain_check = validate_et_data_dir(&valid_etmain);
    assert!(direct_etmain_check.is_valid());
    assert_eq!(direct_etmain_check.base_path, valid_install);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn etkey_detection_and_import_keep_identity() {
    let root = unique_temp_dir("etkey");
    let legacy_home = root.join(".etlegacy");
    fs::create_dir_all(legacy_home.join("etmain")).unwrap();
    fs::write(
        legacy_home.join("etmain").join("etkey"),
        b"0000001002201101011230451234",
    )
    .unwrap();
    fs::create_dir_all(root.join(".etwolf").join("etmain")).unwrap();
    fs::write(root.join(".etwolf").join("etmain").join("etkey"), b"short").unwrap();

    let paths = candidate_etkey_paths(Some(&root), &[]);
    assert!(paths.contains(&legacy_home.join("etmain").join("etkey")));
    let found = detect_etkeys(&paths);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].guid, "101C78A2CF5FAAFA3B38855362F6F579");

    let etgold_home = root.join(".etgold");
    let mut cvars = CvarRegistry::new();
    let guid = finalize_player_identity(&mut cvars, &etgold_home, Some(&found[0].path)).unwrap();
    assert_eq!(guid, "101C78A2CF5FAAFA3B38855362F6F579");
    assert_eq!(cvars.get_str("cl_guid"), Some(guid.as_str()));

    let other_home = root.join(".etgold2");
    let other = finalize_player_identity(&mut CvarRegistry::new(), &other_home, None).unwrap();
    assert_eq!(other.len(), 32);
    assert_ne!(other, guid);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn candidate_paths_include_linux_windows_macos_steam_gog_and_flatpak() {
    let home = PathBuf::from("/home/tester");
    let candidates = candidate_et_data_dirs(Some(&home));
    assert!(candidates.contains(&home.join("etlegacy")));
    assert!(candidates.contains(&home.join(".etlegacy")));
    assert!(candidates.contains(&home.join(".var/app/com.etlegacy.ETLegacy/data/etlegacy")));
    assert!(
        candidates.contains(
            &home.join(".local/share/Steam/steamapps/common/Wolfenstein Enemy Territory")
        )
    );
    assert!(candidates.contains(&PathBuf::from("/usr/share/games/et")));
    assert!(candidates.contains(&home.join("Library/Application Support/etlegacy")));
    assert!(candidates.contains(&PathBuf::from(
        r"C:\Program Files (x86)\Wolfenstein - Enemy Territory"
    )));
    assert!(candidates.contains(&PathBuf::from(
        r"C:\Program Files (x86)\Steam\steamapps\common\Wolfenstein Enemy Territory"
    )));
    assert!(candidates.contains(&PathBuf::from(
        r"C:\GOG Games\Wolfenstein - Enemy Territory"
    )));
}

#[test]
fn os_native_home_path_respects_platform_and_preserves_legacy_dot_etgold() {
    let home = Path::new("/home/alice");
    assert_eq!(
        resolve_default_home_path("linux", Some(home), None, None, |_| false),
        PathBuf::from("/home/alice/.local/share/etgold")
    );
    assert_eq!(
        resolve_default_home_path(
            "linux",
            Some(home),
            Some(Path::new("/data/xdg")),
            None,
            |_| false
        ),
        PathBuf::from("/data/xdg/etgold")
    );
    assert_eq!(
        resolve_default_home_path("macos", Some(home), None, None, |_| false),
        PathBuf::from("/home/alice/Library/Application Support/ETGold")
    );
    assert_eq!(
        resolve_default_home_path(
            "windows",
            Some(Path::new(r"C:\Users\Alice")),
            None,
            Some(Path::new(r"C:\Users\Alice\AppData\Local")),
            |_| false
        ),
        PathBuf::from(r"C:\Users\Alice\AppData\Local").join("ETGold")
    );
    // Existing legacy `~/.etgold` is preserved seamlessly without losing user configs.
    assert_eq!(
        resolve_default_home_path("linux", Some(home), None, None, |p| {
            p == Path::new("/home/alice/.etgold")
        }),
        PathBuf::from("/home/alice/.etgold")
    );
}

#[test]
fn identity_step_creates_first_profile() {
    use etgold_cvar::CvarFlags;
    let home = unique_temp_dir("identity");
    assert!(needs_first_profile(&home, "etmain"));

    let mut cvars = CvarRegistry::new();
    cvars
        .register("name", "^1Rambo", CvarFlags::ARCHIVE)
        .unwrap();
    cvars
        .register_f32("sensitivity", 3.0, CvarFlags::ARCHIVE)
        .unwrap();
    cvars
        .register_f32("m_pitch", 0.022, CvarFlags::ARCHIVE)
        .unwrap();
    cvars
        .register("fs_homepath", home.to_str().unwrap(), CvarFlags::ARCHIVE)
        .unwrap();
    let mut identity = WizardIdentity::from_cvars(&cvars);
    assert_eq!(identity.profile_name, "Rambo");
    assert_eq!(identity.player_name, "^1Rambo");
    assert!(!identity.invert_mouse);

    identity.player_name = "^4Blue^7Fox".to_owned();
    identity.invert_mouse = true;
    apply_wizard_profile(&mut cvars, &identity);
    assert!(!needs_first_profile(&home, "etmain"));
    assert_eq!(cvars.get_str("cl_profile"), Some("Rambo"));
    assert_eq!(cvars.get_str("name"), Some("^4Blue^7Fox"));
    assert!(cvars.get_f32("m_pitch").unwrap() < 0.0);
    // Modern controls by default: the new profile's config rebinds crouch / map over stock.
    assert_eq!(identity.control_scheme, ControlScheme::Modern);
    let cfg = fs::read_to_string(home.join("etmain/profiles/Rambo/etconfig.cfg")).unwrap();
    assert!(cfg.contains("bind CTRL \"+movedown\""), "{cfg}");
    assert!(cfg.contains("bind m \"+mapexpand\""), "{cfg}");
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn texture_pack_onboarding_triggers_with_launch_data_dir_override() {
    let home = unique_temp_dir("override_prompt");
    let et_dir = unique_temp_dir("override_data");

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .add_message::<EtDataPathConfirmedEvent>()
        .init_resource::<WizardState>()
        .init_resource::<CvarStore>()
        .insert_resource(LaunchDataDirOverride(et_dir.clone()))
        .insert_resource(StartupCommands {
            lines: vec![format!("set fs_homepath {}", home.display())],
        })
        .add_systems(Startup, init_wizard_scan_system);
    app.update();

    let wizard = app.world().resource::<WizardState>();
    assert_eq!(wizard.step, OnboardingStep::HdTextures);
    assert_eq!(wizard.resolved_base_path.as_deref(), Some(et_dir.as_path()));
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::FirstLaunchWizard
    );

    let _ = fs::remove_dir_all(&home);
    let _ = fs::remove_dir_all(&et_dir);
}
