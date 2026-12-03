use super::*;

#[test]
fn typed_register_get_set_and_case_insensitive_lookup() {
    let mut reg = CvarRegistry::new();
    reg.register("name", "ETPlayer", CvarFlags::ARCHIVE | CvarFlags::USERINFO)
        .unwrap();
    reg.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
    reg.register_f32("sensitivity", 2.5, CvarFlags::ARCHIVE)
        .unwrap();
    reg.register_bool("cg_drawGun", true, CvarFlags::ARCHIVE)
        .unwrap();

    assert_eq!(reg.len(), 4);
    assert_eq!(reg.get_str("NAME"), Some("ETPlayer"));
    assert_eq!(reg.get_i32("CG_FOV"), Some(90));
    assert!((reg.get_f32("Sensitivity").unwrap() - 2.5).abs() < 1e-6);
    assert_eq!(reg.get_bool("cg_drawgun"), Some(true));

    assert_eq!(reg.get("cg_fov").unwrap().modification_count(), 0);

    reg.set_i32("CG_FOV", 105).unwrap();
    assert_eq!(reg.get_i32("cg_fov"), Some(105));
    assert_eq!(reg.get("cg_fov").unwrap().modification_count(), 1);

    // Setting the same value again must not bump modification_count.
    reg.set_i32("cg_fov", 105).unwrap();
    assert_eq!(reg.get("cg_fov").unwrap().modification_count(), 1);

    reg.set_f32("sensitivity", 1.75).unwrap();
    assert!((reg.get_f32("sensitivity").unwrap() - 1.75).abs() < 1e-6);

    reg.set_bool("cg_drawGun", false).unwrap();
    assert_eq!(reg.get_bool("cg_drawGun"), Some(false));
    assert_eq!(reg.get_str("cg_drawGun"), Some("0"));
}

#[test]
fn rom_init_cheat_and_reset_protection() {
    let mut reg = CvarRegistry::new();
    reg.register("version", "ET 2.60b", CvarFlags::ROM).unwrap();
    reg.register("fs_game", "etmain", CvarFlags::INIT).unwrap();
    reg.register_i32("r_showtris", 0, CvarFlags::CHEAT).unwrap();
    reg.register_i32("com_hunkmegs", 128, CvarFlags::NORESTART)
        .unwrap();
    reg.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();

    assert_eq!(
        reg.set("version", "hacked"),
        Err(CvarError::ReadOnly("version".into()))
    );
    assert_eq!(
        reg.reset("version"),
        Err(CvarError::ReadOnly("version".into()))
    );

    assert_eq!(
        reg.set("fs_game", "legacy"),
        Err(CvarError::WriteProtected("fs_game".into()))
    );
    assert_eq!(
        reg.reset("fs_game"),
        Err(CvarError::WriteProtected("fs_game".into()))
    );

    // force_set bypasses ROM/INIT/CHEAT.
    reg.force_set("fs_game", "legacy").unwrap();
    assert_eq!(reg.get_str("fs_game"), Some("legacy"));

    // Re-registering an engine-owned ROM cvar (e.g. qagame calling
    // `trap_Cvar_Register(&mapname, "mapname", "", CVAR_SERVERINFO | CVAR_ROM)` during
    // `G_Script_ScriptLoad`) must preserve its `force_set` runtime value, while reclaiming a
    // `USER_CREATED` cvar as ROM still resets it to the engine default (`Cvar_Get`).
    reg.register("mapname", "", CvarFlags::SERVERINFO | CvarFlags::ROM)
        .unwrap();
    reg.force_set("mapname", "oasis").unwrap();
    reg.register("mapname", "", CvarFlags::SERVERINFO | CvarFlags::ROM)
        .unwrap();
    assert_eq!(reg.get_str("mapname"), Some("oasis"));

    reg.set("user_spoofed_rom", "hacked").unwrap();
    reg.register("user_spoofed_rom", "official", CvarFlags::ROM)
        .unwrap();
    assert_eq!(reg.get_str("user_spoofed_rom"), Some("official"));

    // Cheat cvar blocked when cheats disabled.
    assert!(!reg.cheats_enabled());
    assert_eq!(
        reg.set_i32("r_showtris", 1),
        Err(CvarError::CheatProtected("r_showtris".into()))
    );

    // Enabling cheats allows modifying CHEAT cvars; disabling resets them.
    reg.set_cheats_enabled(true);
    reg.set_i32("r_showtris", 1).unwrap();
    assert_eq!(reg.get_i32("r_showtris"), Some(1));

    reg.set_cheats_enabled(false);
    assert_eq!(reg.get_i32("r_showtris"), Some(0));

    // reset_all skips NORESTART, INIT, and ROM cvars.
    reg.set_i32("com_hunkmegs", 256).unwrap();
    reg.set_i32("cg_fov", 110).unwrap();
    reg.reset_all();
    assert_eq!(reg.get_i32("cg_fov"), Some(90));
    assert_eq!(reg.get_i32("com_hunkmegs"), Some(256));
    assert_eq!(reg.get_str("fs_game"), Some("legacy"));
}

#[test]
fn latched_cvar_lifecycle_and_archive_cfg() {
    let mut reg = CvarRegistry::new();
    reg.register_i32("r_mode", 4, CvarFlags::ARCHIVE | CvarFlags::LATCH)
        .unwrap();
    reg.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
    reg.register_i32("temp_var", 1, CvarFlags::ARCHIVE | CvarFlags::TEMP)
        .unwrap();

    // Setting a LATCH cvar keeps current value and stores latched_value.
    reg.set_i32("r_mode", 6).unwrap();
    assert_eq!(reg.get_i32("r_mode"), Some(4));
    assert_eq!(reg.get("r_mode").unwrap().latched_value(), Some("6"));
    assert_eq!(reg.get("r_mode").unwrap().modification_count(), 0);

    // archive_cfg writes latched value and skips TEMP cvars.
    let archived = reg.archive_cfg();
    assert_eq!(archived, "seta cg_fov \"90\"\nseta r_mode \"6\"\n");

    // Setting back to active value clears the latch.
    reg.set_i32("r_mode", 4).unwrap();
    assert_eq!(reg.get("r_mode").unwrap().latched_value(), None);

    // Latch again and apply_latched.
    reg.set_i32("r_mode", 8).unwrap();
    let applied = reg.apply_latched();
    assert_eq!(applied, vec!["r_mode".to_string()]);
    assert_eq!(reg.get_i32("r_mode"), Some(8));
    assert_eq!(reg.get("r_mode").unwrap().latched_value(), None);
    assert_eq!(reg.get("r_mode").unwrap().modification_count(), 1);
}

#[test]
fn userinfo_and_tab_completion() {
    let mut reg = CvarRegistry::new();
    reg.register(
        "name",
        "^1Soldier",
        CvarFlags::USERINFO | CvarFlags::ARCHIVE,
    )
    .unwrap();
    reg.register_i32("rate", 25000, CvarFlags::USERINFO)
        .unwrap();
    reg.register("sv_hostname", "ETGold Test", CvarFlags::SERVERINFO)
        .unwrap();
    reg.register("mapname", "oasis", CvarFlags::SERVERINFO)
        .unwrap();
    reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();
    reg.register("cg_drawFPS", "1", CvarFlags::ARCHIVE).unwrap();

    let userinfo = reg.userinfo_string();
    assert_eq!(userinfo.get("name"), Some("^1Soldier"));
    assert_eq!(userinfo.get("rate"), Some("25000"));
    assert_eq!(userinfo.get("sv_hostname"), None);
    assert_eq!(userinfo.to_wire_string(), r"\name\^1Soldier\rate\25000");

    // Info-flagged cvars reject invalid InfoString characters.
    assert!(matches!(
        reg.set("name", "bad;name"),
        Err(CvarError::InvalidInfoValue { .. })
    ));

    // Tab-completion is case-insensitive and alphabetically sorted.
    assert_eq!(reg.complete_prefix("CG_"), vec!["cg_drawFPS", "cg_fov"]);
    assert_eq!(reg.complete_prefix("sv_"), vec!["sv_hostname"]);
    assert!(reg.complete_prefix("nonexistent_").is_empty());
}

#[test]
fn nodefault_and_unsafe_archive_semantics() {
    let mut reg = CvarRegistry::new();
    reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();
    reg.register("con_autoclear", "1", CvarFlags::ARCHIVE_ND)
        .unwrap();
    reg.register("r_mode", "4", CvarFlags::ARCHIVE | CvarFlags::UNSAFE)
        .unwrap();
    reg.register("name", "ETPlayer", CvarFlags::ARCHIVE_ND)
        .unwrap();
    reg.set("name", "etplayer").unwrap(); // case-insensitive default match

    let all = reg.archive_cfg();
    assert!(all.contains("seta cg_fov \"90\"\n"));
    assert!(all.contains("seta r_mode \"4\" unsafe\n"));
    assert!(
        !all.contains("con_autoclear"),
        "NODEFAULT at default is skipped"
    );
    assert!(!all.contains("seta name"));

    reg.set("con_autoclear", "0").unwrap();
    let all = reg.archive_cfg();
    assert!(all.contains("seta con_autoclear \"0\"\n"));

    // `writeconfig -nd` drops every cvar at its default.
    let nd = reg.archive_cfg_with(true);
    assert!(!nd.contains("cg_fov"));
    assert!(nd.contains("seta con_autoclear \"0\"\n"));

    // The `unsafe` marker round-trips through `seta`.
    assert!(
        crate::parse_cfg(&all).contains(&crate::ConfigCommand::SetA {
            name: "r_mode".into(),
            value: "4".into(),
        })
    );
}

#[test]
fn unset_trim_restart_and_server_flags() {
    let mut reg = CvarRegistry::new();
    reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();
    reg.register("cl_guid", "x", CvarFlags::PROTECTED).unwrap();
    reg.register("fs_game", "etmain", CvarFlags::INIT | CvarFlags::SYSTEMINFO)
        .unwrap();
    reg.register("r_secret", "0", CvarFlags::NOTABCOMPLETE)
        .unwrap();
    reg.set("my_alias", "echo hi").unwrap();
    reg.set("other_alias", "echo yo").unwrap();
    reg.set("cg_fov", "110").unwrap();

    assert_eq!(
        reg.unset("cg_fov").unwrap_err(),
        CvarError::NotUserCreated("cg_fov".into())
    );
    assert!(reg.unset("my_alias").is_ok());
    assert!(!reg.contains("my_alias"));

    assert!(reg.complete_prefix("r_").is_empty(), "NOTABCOMPLETE hidden");

    reg.force_set("fs_game", "legacy").unwrap();
    assert_eq!(reg.get_str("fs_game"), Some("legacy"));
    let created = reg
        .register(
            "sv_newthing",
            "1",
            CvarFlags::SERVER_CREATED | CvarFlags::ROM,
        )
        .unwrap();
    assert!(
        created
            .flags()
            .contains(CvarFlags::SERVER_CREATED | CvarFlags::ROM)
    );
    // An engine registration clears SERVER_CREATED; servers cannot add it later.
    reg.register("sv_newthing", "1", CvarFlags::empty())
        .unwrap();
    assert!(
        !reg.get("sv_newthing")
            .unwrap()
            .flags()
            .contains(CvarFlags::SERVER_CREATED)
    );
    reg.register("cg_fov", "90", CvarFlags::SERVER_CREATED)
        .unwrap();
    assert!(
        !reg.get("cg_fov")
            .unwrap()
            .flags()
            .contains(CvarFlags::SERVER_CREATED)
    );

    // cvar_restart drops user cvars and resets the rest (INIT stays).
    assert_eq!(reg.restart(), vec!["other_alias".to_owned()]);
    assert_eq!(reg.get_str("cg_fov"), Some("90"));
    assert_eq!(reg.get_str("fs_game"), Some("legacy"));
    reg.set("tmp", "1").unwrap();
    assert_eq!(reg.trim_user_created(), vec!["tmp".to_owned()]);
}

#[test]
fn generation_and_cached_values_stay_in_sync() {
    let mut reg = CvarRegistry::new();
    assert_eq!(reg.generation(), 0);

    reg.register_f32("cg_fov", 90.5, CvarFlags::ARCHIVE)
        .unwrap();
    let g1 = reg.generation();
    assert!(g1 > 0);
    assert_eq!(reg.get_i32("CG_FOV"), Some(90));
    assert!((reg.get_f32("cg_fov").unwrap() - 90.5).abs() < 1e-6);
    assert_eq!(reg.get_bool("cg_fov"), Some(true));

    // Setting the same value does not bump generation.
    reg.set("cg_fov", "90.5").unwrap();
    assert_eq!(reg.generation(), g1);

    // Changing value bumps generation and refreshes cached values.
    reg.set("CG_FOV", "0").unwrap();
    let g2 = reg.generation();
    assert!(g2 > g1);
    assert_eq!(reg.get_i32("cg_fov"), Some(0));
    assert_eq!(reg.get_f32("cg_fov"), Some(0.0));
    assert_eq!(reg.get_bool("cg_fov"), Some(false));

    // Reset bumps generation and restores cached values.
    reg.reset("cg_fov").unwrap();
    let g3 = reg.generation();
    assert!(g3 > g2);
    assert_eq!(reg.get_i32("cg_fov"), Some(90));
    assert_eq!(reg.get_bool("cg_fov"), Some(true));

    // Remove bumps generation.
    assert!(reg.remove("CG_FOV").is_some());
    assert!(reg.generation() > g3);
    assert!(reg.complete_prefix("").is_empty());
}

#[test]
fn setl_creates_then_latches_and_restart_applies_only_matching() {
    let mut reg = CvarRegistry::new();
    // A new cvar takes the first `setl` value directly and becomes LATCH.
    reg.set_latched("s_device", "hw:0").unwrap();
    assert_eq!(reg.get_str("s_device"), Some("hw:0"));
    assert!(
        reg.get("s_device")
            .unwrap()
            .flags()
            .contains(CvarFlags::LATCH)
    );
    // Further edits wait for the restart.
    reg.set_latched("s_device", "hw:1").unwrap();
    assert_eq!(reg.get_str("s_device"), Some("hw:0"));
    assert_eq!(reg.get("s_device").unwrap().latched_value(), Some("hw:1"));

    reg.register("net_enabled", "1", CvarFlags::LATCH | CvarFlags::ARCHIVE)
        .unwrap();
    reg.set("net_enabled", "3").unwrap();
    assert_eq!(reg.get_i32("net_enabled"), Some(1));

    // `net_restart` only applies the network cvars.
    let applied =
        reg.apply_latched_matching(|n| n.len() > 4 && n[..4].eq_ignore_ascii_case("net_"));
    assert_eq!(applied, vec!["net_enabled".to_owned()]);
    assert_eq!(reg.get_i32("net_enabled"), Some(3));
    assert_eq!(reg.get_str("s_device"), Some("hw:0"));
    assert_eq!(reg.apply_latched(), vec!["s_device".to_owned()]);
    assert_eq!(reg.get_str("s_device"), Some("hw:1"));
}

#[test]
fn add_flags_merges_without_changing_value() {
    let mut reg = CvarRegistry::new();
    reg.register("r_fullscreen", "0", CvarFlags::ARCHIVE)
        .unwrap();
    reg.set("r_fullscreen", "1").unwrap();
    let generation = reg.generation();
    assert!(reg.add_flags("r_fullscreen", CvarFlags::UNSAFE));
    let cvar = reg.get("r_fullscreen").unwrap();
    assert_eq!(cvar.value(), "1");
    assert!(
        cvar.flags()
            .contains(CvarFlags::ARCHIVE | CvarFlags::UNSAFE)
    );
    assert_eq!(reg.generation(), generation);
    assert!(!reg.add_flags("missing", CvarFlags::UNSAFE));
}

#[test]
fn set_safe_blocks_protected_rom_and_init_cvars() {
    let mut reg = CvarRegistry::new();
    reg.register("cl_guid", "abc", CvarFlags::PROTECTED)
        .unwrap();
    reg.register(
        "auth_server",
        "https://example.invalid",
        CvarFlags::PROTECTED | CvarFlags::SYSTEMINFO,
    )
    .unwrap();
    reg.register("version", "ET 2.60b", CvarFlags::ROM).unwrap();
    reg.register("net_qport", "1234", CvarFlags::INIT).unwrap();
    reg.register("fs_game", "etmain", CvarFlags::INIT | CvarFlags::SYSTEMINFO)
        .unwrap();
    reg.register(
        "sv_serverid",
        "1",
        CvarFlags::SERVER_CREATED | CvarFlags::ROM,
    )
    .unwrap();
    reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();

    assert_eq!(
        reg.set_safe("cl_guid", "spoofed").unwrap_err(),
        CvarError::Protected("cl_guid".into())
    );
    assert_eq!(
        reg.set_safe("auth_server", "https://evil.invalid")
            .unwrap_err(),
        CvarError::Protected("auth_server".into())
    );
    assert_eq!(
        reg.set_safe("version", "spoofed").unwrap_err(),
        CvarError::ReadOnly("version".into())
    );
    assert_eq!(
        reg.set_safe("net_qport", "9999").unwrap_err(),
        CvarError::WriteProtected("net_qport".into())
    );
    assert_eq!(reg.get_str("version"), Some("ET 2.60b"));
    assert_eq!(reg.get_str("net_qport"), Some("1234"));

    // Server-managed SYSTEMINFO / SERVER_CREATED cvars remain writable for CS_SYSTEMINFO.
    reg.set_safe("fs_game", "legacy").unwrap();
    assert_eq!(reg.get_str("fs_game"), Some("legacy"));
    reg.set_safe("sv_serverid", "2").unwrap();
    assert_eq!(reg.get_str("sv_serverid"), Some("2"));

    // Regular and unknown cvars remain writable.
    reg.set_safe("cg_fov", "100").unwrap();
    assert_eq!(reg.get_str("cg_fov"), Some("100"));
    reg.set_safe("custom_var", "42").unwrap();
    assert_eq!(reg.get_str("custom_var"), Some("42"));
}

#[test]
fn archive_generation_tracks_only_archived_cvars() {
    let mut reg = CvarRegistry::new();
    assert_eq!(reg.archive_generation(), 0);

    // Non-archived cvar registration & mutation leave archive_generation untouched.
    reg.register("cl_demooffset", "0", CvarFlags::ROM).unwrap();
    reg.register("cg_uinfo", "0 0 125", CvarFlags::USERINFO)
        .unwrap();
    assert_eq!(reg.archive_generation(), 0);
    reg.force_set("cl_demooffset", "65536").unwrap();
    reg.force_set("cg_uinfo", "13 0 100").unwrap();
    reg.set("temp_user", "1").unwrap();
    assert_eq!(reg.archive_generation(), 0);
    assert!(reg.generation() > 0);

    // Registering and modifying ARCHIVE cvars increments archive_generation.
    reg.register("cg_fov", "90", CvarFlags::ARCHIVE).unwrap();
    let a1 = reg.archive_generation();
    assert!(a1 > 0);
    // Setting identical value does not bump archive_generation.
    reg.set("cg_fov", "90").unwrap();
    assert_eq!(reg.archive_generation(), a1);
    reg.set("cg_fov", "105").unwrap();
    let a2 = reg.archive_generation();
    assert!(a2 > a1);

    // Latching an ARCHIVE | LATCH cvar bumps archive_generation since archive_cfg writes it.
    reg.register("r_mode", "4", CvarFlags::ARCHIVE | CvarFlags::LATCH)
        .unwrap();
    let a3 = reg.archive_generation();
    assert!(a3 > a2);
    reg.set("r_mode", "6").unwrap();
    let a4 = reg.archive_generation();
    assert!(a4 > a3);
    // Re-latching the same value does not bump archive_generation.
    reg.set("r_mode", "6").unwrap();
    assert_eq!(reg.archive_generation(), a4);

    // Resetting/removing ARCHIVE cvars bumps archive_generation; non-archived remove doesn't.
    reg.reset("cg_fov").unwrap();
    let a5 = reg.archive_generation();
    assert!(a5 > a4);
    assert!(reg.remove("temp_user").is_some());
    assert_eq!(reg.archive_generation(), a5);
    assert!(reg.remove("cg_fov").is_some());
    assert!(reg.archive_generation() > a5);
}
