use super::*;
use crate::agent::{UA_COMPAT_AUTH, UserAgent};

fn client_cvars() -> CvarRegistry {
    let mut cvars = CvarRegistry::new();
    cvars
        .register("r_wireframe", "0", CvarFlags::CHEAT)
        .unwrap();
    cvars
        .register("cl_maxpackets", "125", CvarFlags::ARCHIVE)
        .unwrap();
    cvars
        .register(
            "auth_server",
            "x",
            CvarFlags::PROTECTED | CvarFlags::SYSTEMINFO,
        )
        .unwrap();
    cvars
        .register("sv_pure", "0", CvarFlags::SYSTEMINFO)
        .unwrap();
    cvars
        .register("pmove_fixed", "0", CvarFlags::empty())
        .unwrap();
    cvars
}

#[test]
fn systeminfo_locks_cheats_and_applies_only_allowed_cvars() {
    let mut cvars = client_cvars();
    cvars.set_cheats_enabled(true);
    cvars.set("r_wireframe", "1").unwrap();

    let change = apply_system_info(
        &mut cvars,
        r"\sv_serverid\4242\sv_cheats\0\sv_pure\1\pmove_fixed\1\pmove_msec\8\cl_maxpackets\15\auth_server\evil\fs_game\legacy\sv_custom\yes",
    );
    assert_eq!(change.server_id, 4242);
    assert_eq!(change.sv_fps, DEFAULT_SV_FPS);
    assert!(!change.cheats && change.pure);
    assert_eq!(change.pmove_fixed, Some(true));
    assert_eq!(change.pmove_msec, Some(8));
    assert_eq!(change.fs_game, "legacy");

    // sv_cheats 0: CHEAT cvars reset and locked.
    assert_eq!(cvars.get_str("r_wireframe"), Some("0"));
    assert!(cvars.set("r_wireframe", "1").is_err());
    // Allowlisted engine cvar and SYSTEMINFO cvar.
    assert_eq!(cvars.get_str("pmove_fixed"), Some("1"));
    assert_eq!(cvars.get_str("sv_pure"), Some("1"));
    // Unknown key: SERVER_CREATED | ROM.
    let custom = cvars.get("sv_custom").unwrap();
    assert!(
        custom
            .flags()
            .contains(CvarFlags::SERVER_CREATED | CvarFlags::ROM)
    );
    // Not allowed: plain user cvar and PROTECTED cvar.
    assert_eq!(cvars.get_str("cl_maxpackets"), Some("125"));
    assert_eq!(cvars.get_str("auth_server"), Some("x"));
    assert!(change.rejected.iter().any(|k| k == "cl_maxpackets"));
    assert!(change.rejected.iter().any(|k| k == "auth_server"));

    // sv_cheats 1 unlocks them again.
    let change = apply_system_info(&mut cvars, r"\sv_cheats\1\sv_fps\40");
    assert!(change.cheats);
    assert_eq!(change.sv_fps, 40);
    assert!(cvars.set("r_wireframe", "1").is_ok());
}

#[test]
fn invalid_fs_game_is_rejected() {
    let mut cvars = client_cvars();
    let change = apply_system_info(&mut cvars, r"\fs_game\..\sv_cheats\0");
    assert_eq!(change.fs_game, "");
    assert!(change.rejected.iter().any(|k| k == "fs_game"));
    assert!(invalid_game_dir("a/b") && invalid_game_dir(".") && !invalid_game_dir("etpro"));
    for bad in [
        "c:", "C:etmain", "a..b", "...", "et\0main", "et main", "tab\t", "\n",
    ] {
        assert!(invalid_game_dir(bad), "{bad:?}");
    }
    for good in ["", "legacy", "n!tmod"] {
        assert!(!invalid_game_dir(good), "{good:?}");
    }
}

#[test]
fn non_positive_sv_fps_falls_back_to_default() {
    let mut cvars = client_cvars();
    assert_eq!(
        apply_system_info(&mut cvars, r"\sv_fps\-20").sv_fps,
        DEFAULT_SV_FPS
    );
    assert_eq!(
        apply_system_info(&mut cvars, r"\sv_fps\0").sv_fps,
        DEFAULT_SV_FPS
    );
}

#[test]
fn cg_uinfo_follows_cvars_and_et_version_is_auth_aware() {
    let mut cvars = CvarRegistry::new();
    assert!(sync_userinfo_cvars(&mut cvars));
    assert_eq!(cvars.get_str("cg_uinfo"), Some("13 0 125"));
    assert!(!sync_userinfo_cvars(&mut cvars), "unchanged");
    let flags = cvars.get("cg_uinfo").unwrap().flags();
    assert!(flags.contains(CvarFlags::USERINFO | CvarFlags::ROM));

    cvars.set("cl_maxpackets", "60").unwrap();
    cvars.set("cl_timeNudge", "-10").unwrap();
    cvars.set("cg_autoAction", "4").unwrap();
    cvars.set("cg_activateLean", "1").unwrap();
    assert!(sync_userinfo_cvars(&mut cvars));
    assert_eq!(cvars.get_str("cg_uinfo"), Some("31 -10 60"));

    let ua = UserAgent::parse(cvars.get_str("etVersion").unwrap());
    assert_eq!(ua.compatible & UA_COMPAT_AUTH, UA_COMPAT_AUTH);
    assert_eq!(cvars.get_str("etVersion"), Some(ET_VERSION));
    assert!(cvars.userinfo_string().get("etVersion").is_some());

    // `etgold` capability handshake cvar is registered USERINFO | ROM alongside `etVersion`.
    let etgold_flags = cvars.get(ETGOLD_USERINFO_KEY).unwrap().flags();
    assert!(etgold_flags.contains(CvarFlags::USERINFO | CvarFlags::ROM));
    assert!(cvars.set(ETGOLD_USERINFO_KEY, "9.9.9 ff").is_err());
    let userinfo = cvars.userinfo_string();
    assert_eq!(
        userinfo.get(ETGOLD_USERINFO_KEY),
        Some(client_etgold_userinfo().as_str())
    );
    let parsed = parse_userinfo_etgold(&userinfo).expect("valid etgold userinfo");
    assert_eq!(parsed.version, current_client_semver().unwrap());
    assert_eq!(parsed.capabilities, EtGoldCapabilities::CLIENT_CAPABILITIES);
}

#[test]
fn etgold_capabilities_bitflags_and_unknown_bit_retention() {
    let mut caps = EtGoldCapabilities::empty();
    assert!(caps.is_empty());
    caps |= EtGoldCapabilities::ETGFX | EtGoldCapabilities::NATIVE_PROTOCOL;
    assert!(caps.contains(EtGoldCapabilities::ETGFX));
    assert!(caps.contains(EtGoldCapabilities::NATIVE_PROTOCOL));
    assert!(!caps.contains(EtGoldCapabilities::ETGOLD_WORLD));
    assert!(caps.intersects(EtGoldCapabilities::ETGFX | EtGoldCapabilities::TERRITORY_HUD));
    assert_eq!(caps.bits(), 0x3);
    assert_eq!(format!("{caps:x}"), "3");

    caps &= EtGoldCapabilities::NATIVE_PROTOCOL;
    assert_eq!(caps, EtGoldCapabilities::NATIVE_PROTOCOL);

    let all = EtGoldCapabilities::ETGFX
        | EtGoldCapabilities::NATIVE_PROTOCOL
        | EtGoldCapabilities::ETGOLD_WORLD
        | EtGoldCapabilities::TERRITORY_HUD;
    assert_eq!(all, EtGoldCapabilities::KNOWN_MASK);
    assert_eq!(all.bits(), 0x0f);

    // Future capability bits survive `from_bits_retain` and are masked by `from_bits_truncate`.
    let future = EtGoldCapabilities::from_bits_retain(0x0080_0005);
    assert!(future.contains(EtGoldCapabilities::ETGFX | EtGoldCapabilities::ETGOLD_WORLD));
    assert_eq!(future.bits(), 0x0080_0005);
    assert_eq!(
        EtGoldCapabilities::from_bits_truncate(0x0080_0005),
        EtGoldCapabilities::ETGFX | EtGoldCapabilities::ETGOLD_WORLD
    );
}

#[test]
fn etgold_userinfo_formatting_budget_and_parsing() {
    let value = client_etgold_userinfo();
    // Compact `<semver> <lowercase-hex>` leaves ample room inside 1024-byte MAX_INFO_STRING.
    let wire_pair_len = 1 + ETGOLD_USERINFO_KEY.len() + 1 + value.len();
    assert!(
        wire_pair_len <= 32,
        "etgold userinfo pair should stay compact, got {wire_pair_len} bytes: {value:?}"
    );
    assert!(!value.contains("0x"));

    let all = EtGoldCapabilities::KNOWN_MASK;
    let formatted = format_etgold_userinfo("1.2.3", all);
    assert_eq!(formatted, "1.2.3 f");
    let parsed = parse_etgold_userinfo(&formatted).unwrap();
    assert_eq!(parsed.version, SemVer::new(1, 2, 3));
    assert_eq!(parsed.capabilities, all);
    assert_eq!(parsed.to_userinfo_value(), "1.2.3 f");

    // Uppercase hex and unknown future bits parse cleanly without panicking.
    let future = parse_etgold_userinfo("2.10.4 1A0F").unwrap();
    assert_eq!(future.version, SemVer::new(2, 10, 4));
    assert_eq!(future.capabilities.bits(), 0x1a0f);

    // Untrusted / malformed payloads degrade to None.
    let overlong = format!("1.0.0 {}", "f".repeat(MAX_ETGOLD_USERINFO_LEN));
    for bad in [
        "",
        "0.1.5",
        "0.1.5 1 extra",
        "0.1.5 0x1",
        "0.1.5 -1",
        "0.1.5 +1",
        "0.1.5 123456789",
        "0.1.5 zzz",
        "0.1 1",
        "01.0.0 1",
        "0.1.5-rc1 1",
        overlong.as_str(),
    ] {
        assert_eq!(parse_etgold_userinfo(bad), None, "{bad:?}");
    }
}

#[test]
fn semver_parsing_and_compatibility_comparison() {
    assert_eq!(parse_semver("0.1.5"), Some(SemVer::new(0, 1, 5)));
    assert_eq!(parse_semver(" v1.20.300 "), Some(SemVer::new(1, 20, 300)));
    assert_eq!(SemVer::new(0, 1, 5).to_string(), "0.1.5");

    assert!(is_client_compatible("0.1.5", "0.1.5"));
    assert!(is_client_compatible("0.1.6", "0.1.5"));
    assert!(is_client_compatible("0.2.0", "0.1.9"));
    assert!(is_client_compatible("1.0.0", "0.99.99"));
    assert!(!is_client_compatible("0.1.5", "0.1.6"));
    assert!(!is_client_compatible("0.1.5", "0.2.0"));
    assert!(!is_client_compatible("0.1.5", "1.0.0"));
    assert!(!is_client_compatible("0.1.5", "garbage"));
    assert!(!is_client_compatible("garbage", "0.1.5"));

    let cur = SemVer::new(0, 1, 5);
    assert!(satisfies_etgold_min(cur, None));
    assert!(satisfies_etgold_min(cur, Some(SemVer::new(0, 1, 5))));
    assert!(satisfies_etgold_min(cur, Some(SemVer::new(0, 1, 0))));
    assert!(!satisfies_etgold_min(cur, Some(SemVer::new(0, 1, 6))));
    assert!(!satisfies_etgold_min(cur, Some(SemVer::new(0, 2, 0))));

    let huge = format!("{}.0.0", "9".repeat(MAX_SEMVER_LEN));
    for bad in [
        "",
        "0",
        "0.1",
        "0.1.2.3",
        "01.2.3",
        "0.01.3",
        "0.1.03",
        "0.1.5-rc1",
        "0.1.5+build",
        "-1.0.0",
        "+1.0.0",
        "a.b.c",
        huge.as_str(),
    ] {
        assert_eq!(parse_semver(bad), None, "{bad:?}");
    }
}

#[test]
fn systeminfo_profile_switch_parsing() {
    let native = InfoString::parse(r"\sv_serverid\7\etgold_profile\native");
    assert_eq!(
        parse_systeminfo_profile(&native),
        Some(ProtocolProfile::EtGoldNative)
    );

    let native_ci = InfoString::parse(r"\etgold_profile\ NATIVE ");
    assert_eq!(
        parse_systeminfo_profile(&native_ci),
        Some(ProtocolProfile::EtGoldNative)
    );

    let classic = InfoString::parse(r"\etgold_profile\classic");
    assert_eq!(
        parse_systeminfo_profile(&classic),
        Some(ProtocolProfile::EtLegacy)
    );

    let absent = InfoString::parse(r"\sv_serverid\7\sv_fps\20");
    assert_eq!(parse_systeminfo_profile(&absent), None);

    let unknown = InfoString::parse(r"\etgold_profile\experimental");
    assert_eq!(parse_systeminfo_profile(&unknown), None);
}

#[test]
fn systeminfo_view_limits_parsing_bounds_and_sanitization() {
    let info = InfoString::parse(r"\sv_minViewDist\12000\sv_fogDist\18000");
    let limits = parse_systeminfo_view_limits(&info);
    assert!(!limits.is_empty());
    assert_eq!(limits.min_view_dist, Some(12_000.0));
    assert_eq!(limits.fog_dist, Some(18_000.0));

    // Positive values outside safe range clamp into [MIN, MAX].
    let clamped =
        parse_systeminfo_view_limits(&InfoString::parse(r"\sv_minViewDist\12\sv_fogDist\9999999"));
    assert_eq!(clamped.min_view_dist, Some(MIN_SERVER_VIEW_DIST));
    assert_eq!(clamped.fog_dist, Some(MAX_SERVER_FOG_DIST));

    // Untrusted, zero, negative, non-finite, or overlong values degrade safely to None.
    let overlong = format!(r"\sv_minViewDist\{}", "9".repeat(32));
    for bad in [
        r"\sv_serverid\1",
        r"\sv_minViewDist\0\sv_fogDist\0",
        r"\sv_minViewDist\-500\sv_fogDist\-1",
        r"\sv_minViewDist\NaN\sv_fogDist\inf",
        r"\sv_minViewDist\garbage\sv_fogDist\",
        overlong.as_str(),
    ] {
        let parsed = parse_systeminfo_view_limits(&InfoString::parse(bad));
        assert!(parsed.is_empty(), "{bad:?} -> {parsed:?}");
    }

    // `apply_system_info` populates `view_limits` and registers server-controlled ROM cvars.
    let mut cvars = client_cvars();
    let change = apply_system_info(&mut cvars, r"\sv_minViewDist\14000\sv_fogDist\16000");
    assert_eq!(change.view_limits.min_view_dist, Some(14_000.0));
    assert_eq!(change.view_limits.fog_dist, Some(16_000.0));
    assert_eq!(cvars.get_str(SV_MIN_VIEW_DIST_KEY), Some("14000"));
    assert_eq!(cvars.get_str(SV_FOG_DIST_KEY), Some("16000"));
}

#[test]
fn systeminfo_maps_format_and_parse_prioritize_egw_and_sanitize() {
    let formatted = format_systeminfo_maps(
        &["IronValley", "valley_east", "../evil"],
        &["oasis", "goldrush", "ironvalley"],
    );
    assert_eq!(formatted, "goldrush ironvalley oasis valley_east");

    let info = InfoString::parse(&format!(r"\{SV_ETGOLD_MAPS_KEY}\{formatted} ../bad;cmd"));
    assert_eq!(
        parse_systeminfo_maps(&info),
        vec!["goldrush", "ironvalley", "oasis", "valley_east"]
    );

    let many_bsp: Vec<String> = (0..160).map(|i| format!("custom_bsp_{i:03}")).collect();
    let bounded = format_systeminfo_maps(&["ironvalley".to_owned()], &many_bsp);
    assert!(bounded.len() <= MAX_SV_ETGOLD_MAPS_LEN);
    assert!(bounded.split_whitespace().any(|m| m == "ironvalley"));
}

#[test]
fn systeminfo_cannot_rewrite_player_created_vstr_aliases() {
    let mut cvars = CvarRegistry::new();
    cvars.set("nextrot", "vstr rot2").unwrap();
    assert!(
        cvars
            .get("nextrot")
            .unwrap()
            .flags()
            .contains(CvarFlags::USER_CREATED)
    );
    let change = apply_system_info(
        &mut cvars,
        "\\nextrot\\seta com_updatefeed http://evil.example/o/r\\sv_cheats\\0",
    );
    assert_eq!(cvars.get_str("nextrot"), Some("vstr rot2"));
    assert!(change.rejected.iter().any(|k| k == "nextrot"));
}
