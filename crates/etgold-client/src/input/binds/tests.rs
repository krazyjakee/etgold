use super::*;

#[test]
fn quake_key_name_parsing_and_roundtrip() {
    let cases = [
        ("MOUSE1", InputKey::Mouse(MouseButton::Left), "MOUSE1"),
        ("mouse2", InputKey::Mouse(MouseButton::Right), "MOUSE2"),
        ("MOUSE3", InputKey::Mouse(MouseButton::Middle), "MOUSE3"),
        ("SPACE", InputKey::Key(KeyCode::Space), "SPACE"),
        ("SHIFT", InputKey::Key(KeyCode::ShiftLeft), "SHIFT"),
        ("CTRL", InputKey::Key(KeyCode::ControlLeft), "CTRL"),
        ("TAB", InputKey::Key(KeyCode::Tab), "TAB"),
        ("~", InputKey::Key(KeyCode::Backquote), "~"),
        ("`", InputKey::Key(KeyCode::Backquote), "~"),
        ("w", InputKey::Key(KeyCode::KeyW), "W"),
        ("Z", InputKey::Key(KeyCode::KeyZ), "Z"),
        ("f1", InputKey::Key(KeyCode::F1), "F1"),
        ("F12", InputKey::Key(KeyCode::F12), "F12"),
        ("MWHEELUP", InputKey::WheelUp, "MWHEELUP"),
        ("MWHEELDOWN", InputKey::WheelDown, "MWHEELDOWN"),
    ];

    for (raw, expected, canonical) in cases {
        let parsed = InputKey::from_quake_name(raw);
        assert_eq!(parsed, Some(expected), "failed to parse {raw}");
        assert_eq!(expected.to_quake_name(), canonical);
        assert_eq!(InputKey::from_quake_name(canonical), Some(expected));
    }

    assert_eq!(InputKey::from_quake_name(""), None);
    assert_eq!(InputKey::from_quake_name("NONEXISTENT_KEY"), None);

    // Legacy aliases still parse; ET:Legacy right-hand names are canonical.
    assert_eq!(
        InputKey::from_quake_name("RSHIFT"),
        Some(InputKey::Key(KeyCode::ShiftRight))
    );
    assert_eq!(
        InputKey::Key(KeyCode::ShiftRight).to_quake_name(),
        "RIGHTSHIFT"
    );
    assert_eq!(
        InputKey::from_quake_name("kp_numlock"),
        Some(InputKey::Key(KeyCode::NumLock))
    );
    assert_eq!(
        InputKey::from_quake_name("US_SLASH"),
        Some(InputKey::Key(keyboard::US_SLASH))
    );
    assert_ne!(
        InputKey::from_quake_name("US_SLASH"),
        InputKey::from_quake_name("/")
    );
    assert_eq!(
        InputKey::from_quake_name("US_1"),
        Some(InputKey::Key(KeyCode::Digit1))
    );
    assert_eq!(InputKey::Key(KeyCode::F13).to_quake_name(), "F13");
    // Every canonical name round-trips.
    for name in InputKey::all_names() {
        let key = InputKey::from_quake_name(name).expect(name);
        assert_eq!(key.to_quake_name(), name);
    }
}

#[test]
fn pad_key_names_match_et_legacy_table() {
    assert_eq!(PAD_KEY_NAMES.len(), 31);
    assert_eq!(
        InputKey::from_quake_name("pad0_a"),
        Some(InputKey::Pad(PadKey::A))
    );
    assert_eq!(PadKey::LeftStickUp.name(), "PAD0_LEFTSTICK_UP");
    assert_eq!(PadKey::RightTrigger.name(), "PAD0_RIGHTTRIGGER");
    assert_eq!(PadKey::Touchpad.name(), "PAD0_TOUCHPAD");
    let mut table = KeyBindTable::empty();
    assert!(table.bind_name("PAD0_A", "+moveup"));
    assert_eq!(table.get(InputKey::Pad(PadKey::A)), Some("+moveup"));
    assert!(table.write_bindings().contains("bind PAD0_A \"+moveup\""));
}

#[test]
fn extra_mouse_buttons_bind_across_backends() {
    let mouse6 = InputKey::from_quake_name("MOUSE6").unwrap();
    assert_eq!(mouse6.to_quake_name(), "MOUSE6");
    // X11 raw button 10 / Wayland BTN_TASK both name MOUSE6 and hit the same bind.
    let x11 = InputKey::Mouse(MouseButton::Other(MOUSE_EXTRA_BASE));
    let wayland = InputKey::Mouse(MouseButton::Other(EVDEV_BTN_TASK));
    assert_eq!(x11.to_quake_name(), "MOUSE6");
    assert_eq!(wayland.to_quake_name(), "MOUSE6");
    let mut table = KeyBindTable::empty();
    table.bind(wayland, "+attack2");
    assert_eq!(table.get(x11), Some("+attack2"));
    assert_eq!(table.get_by_name("mouse6"), Some("+attack2"));
    assert_eq!(
        InputKey::Mouse(MouseButton::Other(MOUSE_EXTRA_BASE + 2)).to_quake_name(),
        "MOUSE8"
    );
}

#[test]
fn key_name_completion() {
    let found = complete_key_name("pad0_left");
    assert!(found.contains(&"PAD0_LEFTSTICK_UP".to_owned()));
    assert!(found.contains(&"PAD0_LEFTTRIGGER".to_owned()));
    assert!(complete_key_name("mouse1").contains(&"MOUSE1".to_owned()));
    assert!(complete_key_name("mouse1").contains(&"MOUSE16".to_owned()));
}

#[test]
fn control_schemes_switch_cleanly() {
    let modern = KeyBindTable::default_for(ControlScheme::Modern);
    assert_eq!(modern.get_by_name("CTRL"), Some("+movedown"));
    assert_eq!(modern.get_by_name("c"), Some("+movedown"));
    assert_eq!(modern.get_by_name("x"), Some("+prone"));
    assert_eq!(modern.get_by_name("m"), Some("+mapexpand"));
    assert_eq!(modern.get_by_name("n"), Some("mvactivate"));
    assert_eq!(modern.get_by_name("RIGHTCTRL"), Some("+topshots"));

    let mut classic = modern.clone();
    classic.apply_control_scheme(ControlScheme::Classic);
    assert_eq!(classic.get_by_name("CTRL"), Some("+topshots"));
    assert_eq!(classic.get_by_name("m"), Some("mvactivate"));
    assert_eq!(classic.get_by_name("g"), Some("+mapexpand"));
    assert_eq!(classic.get_by_name("n"), None);
    assert_eq!(classic.get_by_name("RIGHTCTRL"), None);

    classic.apply_control_scheme(ControlScheme::Modern);
    assert_eq!(classic, modern);

    // Every override round-trips through the `bind` lines written into a new profile.
    let mut from_cfg = KeyBindTable::empty();
    for line in ControlScheme::Modern.bind_cfg_lines().lines() {
        let parts: Vec<_> = line.splitn(3, ' ').collect();
        assert_eq!(parts[0], "bind");
        assert!(from_cfg.bind_name(parts[1], parts[2].trim_matches('"')));
    }
    for (key, cmd) in ControlScheme::Modern.bind_overrides() {
        assert_eq!(from_cfg.get_by_name(key), Some(*cmd), "{key}");
    }
}

#[test]
fn default_et_binds_cover_core_muscle_memory() {
    let table = KeyBindTable::default_et();
    // Stock `etmain/default.cfg` extras.
    for (key, command) in [
        ("8", "weaponbank 8"),
        ("9", "weaponbank 9"),
        ("0", "weaponbank 10"),
        ("=", "zoomin"),
        ("-", "zoomout"),
        (",", "mapzoomout"),
        (".", "mapzoomin"),
        ("ALT", "+stats"),
        ("CAPSLOCK", "+speed"),
        ("RIGHTCTRL", "+topshots"),
        ("o", "+objectives"),
        ("z", "mp_fireteammsg"),
        ("k", "mp_fireteamadmin"),
        ("F4", "notready"),
    ] {
        assert_eq!(table.get_by_name(key), Some(command), "{key}");
    }
    assert_eq!(table.get_by_name("w"), Some("+forward"));
    assert_eq!(table.get_by_name("s"), Some("+back"));
    assert_eq!(table.get_by_name("a"), Some("+moveleft"));
    assert_eq!(table.get_by_name("d"), Some("+moveright"));
    assert_eq!(table.get_by_name("SPACE"), Some("+moveup"));
    assert_eq!(table.get_by_name("c"), Some("+movedown"));
    assert_eq!(table.get_by_name("CTRL"), Some("+movedown"));
    assert_eq!(table.get_by_name("x"), Some("+prone"));
    assert_eq!(table.get_by_name("SHIFT"), Some("+sprint"));
    assert_eq!(table.get_by_name("q"), Some("+leanleft"));
    assert_eq!(table.get_by_name("e"), Some("+leanright"));
    assert_eq!(table.get_by_name("r"), Some("+reload"));
    assert_eq!(table.get_by_name("f"), Some("+activate"));
    assert_eq!(table.get_by_name("l"), Some("OpenLimboMenu"));
    assert_eq!(table.get_by_name("TAB"), Some("+scores"));
    assert_eq!(table.get_by_name("v"), Some("mp_quickmessage"));
    assert_eq!(table.get_by_name("F1"), Some("vote yes"));
    assert_eq!(table.get_by_name("F2"), Some("vote no"));
    assert_eq!(table.get_by_name("~"), Some("toggleconsole"));
    for bank in 1..=7 {
        let key = bank.to_string();
        let expected = format!("weaponbank {bank}");
        assert_eq!(table.get_by_name(&key), Some(expected.as_str()));
    }
}

#[test]
fn bind_unbind_and_export_cfg() {
    let mut table = KeyBindTable::empty();
    assert!(table.bind_name("MOUSE1", "+attack"));
    assert!(table.bind_name("k", "kill"));
    assert!(!table.bind_name("NOT_A_KEY", "say hi"));
    assert_eq!(table.len(), 2);

    let cfg = table.write_bindings();
    assert!(cfg.contains("bind K \"kill\""));
    assert!(cfg.contains("bind MOUSE1 \"+attack\""));

    assert!(
        table
            .write_bindings()
            .starts_with("unbindall\nbind K \"kill\"\n")
    );
    assert_eq!(table.bindlist_lines()[0], "K               \"kill\"");

    assert_eq!(table.unbind_name("k"), Some("kill".to_owned()));
    assert_eq!(table.len(), 1);
    table.unbind_all();
    assert!(table.is_empty());
}

/// Runs `.cfg` text through `Cbuf` splitting + `Cmd_TokenizeString` + `bind` like `exec`.
fn exec_binds(cfg: &str, table: &mut KeyBindTable) {
    for line in split_command_text(cfg) {
        let args = etgold_cvar::CmdArgs::tokenize(line);
        if args.argv(0).eq_ignore_ascii_case("bind") && args.argc() >= 3 {
            assert!(table.bind_name(args.argv(1), join_bind_command(&args.tokens()[2..])));
        }
    }
}

#[test]
fn bind_command_and_export_round_trip_quotes() {
    let console = |line: &str| {
        let args = etgold_cvar::CmdArgs::tokenize(line);
        join_bind_command(&args.tokens()[2..])
    };
    // `bind k say "hello; world"` keeps its quoted `;` inside one `say`.
    let say = console(r#"bind k say "hello; world""#);
    assert_eq!(say, r#"say "hello; world""#);
    assert_eq!(split_command_text(&say), vec![say.as_str()]);
    // A single quoted argument is still a compound bind.
    assert_eq!(
        console(r#"bind w "+forward; +sprint""#),
        "+forward; +sprint"
    );
    assert_eq!(console("bind x weaponbank 3"), "weaponbank 3");

    let mut table = KeyBindTable::empty();
    table.bind_name("k", say.clone());
    table.bind_name("w", "+forward; +sprint");
    table.bind_name("n", "echo a\necho b");
    table.bind_name("m", r#"say "a;b"; echo hi"#);
    let cfg = table.write_bindings();
    assert!(cfg.contains("bind K say \"hello; world\"\n"), "{cfg}");
    assert!(cfg.contains("bind W \"+forward; +sprint\"\n"), "{cfg}");
    assert!(cfg.contains("bind N \"echo a;echo b\"\n"), "{cfg}");
    assert!(cfg.contains("bind M \"say 'a;b'; echo hi\"\n"), "{cfg}");
    assert_eq!(cfg.lines().count(), 5, "no line breaks leak: {cfg}");

    let mut reloaded = KeyBindTable::empty();
    exec_binds(&cfg, &mut reloaded);
    assert_eq!(reloaded.len(), 4);
    assert_eq!(reloaded.get_by_name("k"), Some(say.as_str()));
    assert_eq!(reloaded.get_by_name("w"), Some("+forward; +sprint"));
    assert_eq!(reloaded.get_by_name("n"), Some("echo a;echo b"));
    assert_eq!(reloaded.get_by_name("m"), Some("say 'a;b'; echo hi"));
    // A second save is byte-identical.
    assert_eq!(reloaded.write_bindings(), cfg);
}
