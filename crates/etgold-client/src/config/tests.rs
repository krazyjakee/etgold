use super::profiles::run_profile_command;
use super::*;
use crate::cmd::{CmdContext, CommandRegistry, execute_frame};
use crate::input::KButtons;
use crate::ui::ConsoleState;
use etgold_cvar::{CmdArgs, CvarFlags};

fn temp_home(label: &str) -> PathBuf {
    let name = format!("etgold-config-{label}-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(DEFAULT_GAME)).unwrap();
    dir
}

fn client_cvars(home: &Path, basepath: &str) -> CvarRegistry {
    let mut cv = CvarRegistry::new();
    cv.register("name", "ETPlayer", CvarFlags::ARCHIVE | CvarFlags::USERINFO)
        .unwrap();
    cv.register_f32("sensitivity", 2.5, CvarFlags::ARCHIVE)
        .unwrap();
    cv.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
    cv.register("fs_basepath", "", CvarFlags::ARCHIVE).unwrap();
    cv.register("fs_homepath", "", CvarFlags::ARCHIVE).unwrap();
    cv.register("fs_game", DEFAULT_GAME, CvarFlags::INIT)
        .unwrap();
    cv.set("fs_homepath", home.to_str().unwrap()).unwrap();
    cv.set("fs_basepath", basepath).unwrap();
    cv
}

/// A client "launch": steps the startup machine and runs the command buffer each frame.
struct Client {
    state: ConfigState,
    buffer: CommandBuffer,
    registry: CommandRegistry,
    cvars: CvarRegistry,
    binds: KeyBindTable,
    buttons: KButtons,
    console: ConsoleState,
    dispatched: Vec<CmdArgs>,
}

impl Client {
    /// `basepath` is the directory the launcher mounted (`""` when none).
    fn launch(home: &Path, startup: &StartupCommands, basepath: &str) -> Self {
        let mut client = Self::start(home, startup, basepath);
        client.frames(startup, 10);
        assert!(client.state.is_loaded());
        client
    }

    fn start(home: &Path, startup: &StartupCommands, basepath: &str) -> Self {
        let mut client = Self {
            state: ConfigState::default(),
            buffer: CommandBuffer::new(),
            registry: CommandRegistry::with_builtins(),
            cvars: client_cvars(home, basepath),
            binds: KeyBindTable::default_et(),
            buttons: KButtons::default(),
            console: ConsoleState::default(),
            dispatched: Vec::new(),
        };
        client.console.scrollback.clear();
        register_profile_cvars(&mut client.cvars);
        apply_startup_variables(&mut client.cvars, startup);
        client
    }

    fn frames(&mut self, startup: &StartupCommands, count: usize) {
        for _ in 0..count {
            self.state
                .step(true, &mut self.buffer, &mut self.cvars, startup);
            let mut ctx = CmdContext {
                buffer: &mut self.buffer,
                registry: &self.registry,
                cvars: &mut self.cvars,
                binds: &mut self.binds,
                buttons: &mut self.buttons,
                console: &mut self.console,
                vfs: None,
                connected: false,
                dispatched: Vec::new(),
                forwarded: Vec::new(),
            };
            execute_frame(&mut ctx);
            self.dispatched.extend(ctx.dispatched);
        }
    }

    /// Clean shutdown: persist and drop the pid file.
    fn quit(mut self) {
        self.state.write_if_changed(&self.cvars, &self.binds);
        self.state.remove_pid();
    }
}

#[test]
fn startup_exec_order_and_command_line_overrides() {
    let home = temp_home("order");
    let game = home.join(DEFAULT_GAME);
    std::fs::write(game.join("default.cfg"), "seta cg_fov 80\necho default\n").unwrap();
    std::fs::write(
        game.join(CONFIG_NAME),
        "seta cg_fov 100\nseta name FromConfig\nseta fs_basepath /old\necho etconfig\n",
    )
    .unwrap();
    std::fs::write(game.join("autoexec.cfg"), "echo autoexec\n").unwrap();

    let startup = StartupCommands {
        lines: vec!["set name Foo".into(), "connect 127.0.0.1:27960".into()],
    };
    let client = Client::launch(&home, &startup, "/mounted");
    let printed: Vec<String> = client.console.scrollback.iter().cloned().collect();
    assert_eq!(
        printed,
        vec![
            "execing default.cfg",
            "default",
            "execing profiles/default/etconfig.cfg",
            "etconfig",
            "execing autoexec.cfg",
            "autoexec",
        ]
    );
    assert_eq!(client.cvars.get_i32("cg_fov"), Some(100));
    assert_eq!(
        client.cvars.get_str("name"),
        Some("Foo"),
        "+set beats the config"
    );
    // The mounted data path wins over the stale one in etconfig.cfg.
    assert_eq!(client.cvars.get_str("fs_basepath"), Some("/mounted"));
    // `+connect` runs once, after the configs.
    let local: Vec<(&str, &str)> = client
        .dispatched
        .iter()
        .map(|a| (a.argv(0), a.argv(1)))
        .collect();
    assert_eq!(local, vec![("connect", "127.0.0.1:27960")]);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn server_game_switch_execs_only_the_new_game_config() {
    let home = temp_home("gameswitch");
    let startup = StartupCommands {
        lines: vec!["set fs_game etmain".into()],
    };
    let mut client = Client::launch(&home, &startup, "");
    client.binds.bind_name("k", "+attack");
    let legacy = home.join("legacy");
    let profile_dir = legacy.join("profiles").join("default");
    std::fs::create_dir_all(&profile_dir).unwrap();
    std::fs::write(legacy.join("default.cfg"), "unbindall\necho default\n").unwrap();
    std::fs::write(legacy.join("autoexec.cfg"), "echo autoexec\n").unwrap();
    std::fs::write(
        profile_dir.join(CONFIG_NAME),
        "seta cg_fov 110\necho legacy\n",
    )
    .unwrap();

    // A server's systeminfo switched the game folder (`FS_ConditionalRestart`).
    client.cvars.force_set("fs_game", "legacy").unwrap();
    client.state.restart_configs();
    client.console.scrollback.clear();
    client.frames(&startup, 10);
    assert!(client.state.is_loaded());

    let printed: Vec<String> = client.console.scrollback.iter().cloned().collect();
    assert_eq!(
        printed,
        vec!["execing profiles/default/etconfig.cfg", "legacy"],
        "only the game folder's etconfig.cfg runs (FS_Restart)"
    );
    assert_eq!(client.cvars.get_i32("cg_fov"), Some(110));
    assert_eq!(client.binds.get_by_name("k"), Some("+attack"));
    assert_eq!(
        client.cvars.get_str("fs_game"),
        Some("legacy"),
        "+set fs_game does not undo the server's game"
    );
    // The next (non-game) restart runs the full startup sequence again.
    assert!(!client.state.game_restart);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn sensitivity_binds_and_basepath_survive_restart() {
    let home = temp_home("persist");
    let startup = StartupCommands::default();

    let mut first = Client::launch(&home, &startup, "");
    first.state.sync_with_disk(&first.cvars);
    first.cvars.set("sensitivity", "4.5").unwrap();
    first.cvars.set("fs_basepath", "/games/et").unwrap();
    first.binds.bind_name("k", "+attack");
    first.binds.unbind_name("w");
    assert!(first.state.write_if_changed(&first.cvars, &first.binds));
    assert!(
        !first.state.write_if_changed(&first.cvars, &first.binds),
        "unchanged"
    );

    let second = Client::launch(&home, &startup, "");
    assert_eq!(second.cvars.get_f32("sensitivity"), Some(4.5));
    assert_eq!(second.binds.get_by_name("k"), Some("+attack"));
    assert_eq!(second.binds.get_by_name("w"), None);
    assert_eq!(second.binds, first.binds);

    assert_eq!(
        persisted_base_path(&home, DEFAULT_GAME, None),
        Some(PathBuf::from("/games/et"))
    );
    assert_eq!(
        persisted_base_path(&home, "legacy", None),
        Some(PathBuf::from("/games/et")),
        "falls back to etmain"
    );
    assert_eq!(
        persisted_base_path(&home.join("nope"), DEFAULT_GAME, None),
        None
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn startup_commands_split_sets_from_commands() {
    let startup = StartupCommands {
        lines: vec![
            "set name \"Foo Bar\"".into(),
            "exec my.cfg".into(),
            "set fs_game legacy".into(),
            "set fs_homepath /tmp/h".into(),
            "connect host:27960".into(),
        ],
    };
    assert_eq!(
        startup.variables(),
        vec![
            ("name".to_owned(), "Foo Bar".to_owned()),
            ("fs_game".to_owned(), "legacy".to_owned()),
            ("fs_homepath".to_owned(), "/tmp/h".to_owned()),
        ]
    );
    assert_eq!(
        startup.commands(),
        vec!["exec my.cfg", "connect host:27960"]
    );
    assert_eq!(startup.fs_game(), "legacy");
    assert_eq!(
        startup.home_path(|| PathBuf::from("/d")),
        PathBuf::from("/tmp/h")
    );

    let bad = StartupCommands {
        lines: vec!["set fs_game ../x".into()],
    };
    assert_eq!(bad.fs_game(), DEFAULT_GAME);
    assert_eq!(bad.home_path(|| PathBuf::from("/d")), PathBuf::from("/d"));
    assert_eq!(quote_arg("a b"), "\"a b\"");
}

#[test]
fn fs_basegame_is_an_init_cvar_set_from_the_command_line() {
    let startup = StartupCommands {
        lines: vec!["set fs_basegame basemod".into()],
    };
    assert_eq!(startup.fs_basegame(), "basemod");
    let bad = StartupCommands {
        lines: vec!["set fs_basegame ../x".into()],
    };
    assert_eq!(bad.fs_basegame(), "");

    let mut reg = CvarRegistry::new();
    register_profile_cvars(&mut reg);
    assert_eq!(current_base_game(&reg), "");
    apply_startup_variables(&mut reg, &startup);
    assert_eq!(current_base_game(&reg), "basemod");
    assert!(reg.set("fs_basegame", "other").is_err(), "CVAR_INIT");
    let config = VfsConfig::new("/b", "/h", "legacy").with_base_game(current_base_game(&reg));
    assert_eq!(config.fs_basegame.as_deref(), Some("basemod"));
    assert_eq!(quote_arg("host:27960"), "host:27960");
}

#[test]
fn two_profiles_keep_separate_names_binds_and_history() {
    let home = temp_home("profiles");
    let game = home.join(DEFAULT_GAME);
    let alice = StartupCommands {
        lines: vec!["set cl_profile alice".into()],
    };
    let bob = StartupCommands {
        lines: vec!["set cl_profile bob".into()],
    };

    let mut first = Client::launch(&home, &alice, "");
    assert_eq!(first.cvars.get_str("cl_profile"), Some("alice"));
    first.cvars.set("name", "^1Alice").unwrap();
    first.binds.bind_name("k", "say alice");
    first.quit();

    let mut second = Client::launch(&home, &bob, "");
    assert_eq!(
        second.cvars.get_str("name"),
        Some("ETPlayer"),
        "fresh profile"
    );
    second.cvars.set("name", "Bob").unwrap();
    second.binds.bind_name("k", "say bob");
    let history = second.state.history_path().unwrap();
    assert_eq!(history, game.join("profiles/bob/etl-history"));
    second.quit();

    // The first profile became the default; it loads without `+set cl_profile`.
    let again = Client::launch(&home, &StartupCommands::default(), "");
    assert_eq!(again.state.profile().unwrap().name, "alice");
    assert_eq!(again.cvars.get_str("cl_defaultProfile"), Some("alice"));
    assert_eq!(again.cvars.get_str("name"), Some("^1Alice"));
    assert_eq!(again.binds.get_by_name("k"), Some("say alice"));
    again.quit();
    let again = Client::launch(&home, &bob, "");
    assert_eq!(again.cvars.get_str("name"), Some("Bob"));
    assert_eq!(again.binds.get_by_name("k"), Some("say bob"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn crashed_session_offers_safe_mode() {
    let home = temp_home("crash");
    let profile_dir = home.join(DEFAULT_GAME).join("profiles").join("p");
    std::fs::create_dir_all(&profile_dir).unwrap();
    std::fs::write(
        profile_dir.join(CONFIG_NAME),
        "seta r_mode \"4\" unsafe\nseta cg_fov 100\n",
    )
    .unwrap();
    // A killed process left its pid behind.
    let stale = std::process::id().wrapping_add(1);
    std::fs::write(profile_dir.join(profile::PID_FILE), stale.to_string()).unwrap();

    let startup = StartupCommands {
        lines: vec!["set cl_profile p".into()],
    };
    let mut client = Client::start(&home, &startup, "");
    client
        .cvars
        .register("r_mode", "-1", CvarFlags::ARCHIVE | CvarFlags::UNSAFE)
        .unwrap();
    client.frames(&startup, 5);
    assert_eq!(
        client.state.crash_prompt(),
        Some("p"),
        "configs wait for the answer"
    );
    assert!(!client.state.is_loaded());
    let pid = std::fs::read_to_string(profile_dir.join(profile::PID_FILE)).unwrap();
    assert_eq!(
        pid,
        std::process::id().to_string(),
        "our pid replaces the stale one"
    );

    client.state.answer_crash_prompt(true);
    client.frames(&startup, 5);
    assert!(client.state.is_loaded());
    assert_eq!(
        client.cvars.get_i32("r_mode"),
        Some(-1),
        "unsafe cvar kept its default"
    );
    assert_eq!(client.cvars.get_i32("cg_fov"), Some(100));
    assert_eq!(client.cvars.get_bool("com_crashed"), Some(false));
    assert!(
        client
            .console
            .scrollback
            .iter()
            .any(|l| l.contains("r_mode is unsafe"))
    );

    // A clean exit removes the pid file: no prompt next time.
    client.quit();
    assert!(!profile_dir.join(profile::PID_FILE).exists());
    let next = Client::launch(&home, &startup, "");
    assert_eq!(next.state.crash_prompt(), None);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn live_profile_switch_saves_old_and_loads_new_without_restart() {
    let home = temp_home("live_switch");
    let game = home.join(DEFAULT_GAME);
    profile::create_profile_with_settings(&game, "Alice", "^1Alice", 4.0, false, "").unwrap();
    profile::create_profile_with_settings(&game, "Bob", "^4Bob", 1.8, true, "").unwrap();

    let startup = StartupCommands {
        lines: vec![
            "set cl_profile Alice".into(),
            "set name StartupOverride".into(),
        ],
    };
    let mut client = Client::launch(&home, &startup, "/mounted");
    assert_eq!(client.cvars.get_str("cl_profile"), Some("Alice"));
    assert_eq!(client.cvars.get_str("name"), Some("StartupOverride"));
    client.cvars.set("name", "^1AliceLive").unwrap();
    client.binds.bind_name("k", "say alice_live");

    let switched = client
        .state
        .switch_profile(
            "bob",
            &mut client.cvars,
            &mut client.binds,
            &mut client.buffer,
        )
        .unwrap();
    assert_eq!(switched, "Bob");
    client.frames(&startup, 8);
    assert!(client.state.is_loaded());
    assert_eq!(client.cvars.get_str("cl_profile"), Some("Bob"));
    assert_eq!(client.cvars.get_str("name"), Some("^4Bob"));
    assert_eq!(client.cvars.get_f32("sensitivity"), Some(1.8));
    assert!(client.cvars.get_f32("m_pitch").unwrap() < 0.0);
    assert_eq!(client.cvars.get_str("fs_basepath"), Some("/mounted"));
    assert_eq!(client.binds.get_by_name("k"), Some("mp_fireteamadmin"));
    assert!(
        !profile::profile_dir(&game, "Alice")
            .join(profile::PID_FILE)
            .exists()
    );
    assert!(
        profile::profile_dir(&game, "Bob")
            .join(profile::PID_FILE)
            .exists()
    );

    // Switching back to Alice restores the live edits saved before leaving Alice.
    client
        .state
        .switch_profile(
            "Alice",
            &mut client.cvars,
            &mut client.binds,
            &mut client.buffer,
        )
        .unwrap();
    client.frames(&startup, 8);
    assert_eq!(client.cvars.get_str("name"), Some("^1AliceLive"));
    assert_eq!(client.binds.get_by_name("k"), Some("say alice_live"));
    client.quit();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn live_rename_and_delete_active_profile() {
    let home = temp_home("live_rename_delete");
    let game = home.join(DEFAULT_GAME);
    let startup = StartupCommands::default();
    let mut client = Client::launch(&home, &startup, "");
    assert_eq!(client.cvars.get_str("cl_profile"), Some("default"));

    // Rename active "default" profile live without restart.
    let renamed = client
        .state
        .rename_profile("default", "Commander", &mut client.cvars, &client.binds)
        .unwrap();
    assert_eq!(renamed, "Commander");
    assert_eq!(client.cvars.get_str("cl_profile"), Some("Commander"));
    assert_eq!(client.cvars.get_str("cl_defaultProfile"), Some("Commander"));
    assert_eq!(profile::list_profiles(&game), vec!["Commander"]);
    assert!(
        profile::profile_dir(&game, "Commander")
            .join(profile::PID_FILE)
            .exists()
    );

    // Cannot delete the sole remaining active profile.
    assert!(matches!(
        client.state.delete_profile(
            "Commander",
            &mut client.cvars,
            &mut client.binds,
            &mut client.buffer,
        ),
        Err(profile::ProfileError::Active { .. })
    ));

    // Once another profile exists, deleting the active profile switches live and removes it.
    profile::create_profile_with_settings(&game, "Scout", "^2Scout", 3.0, false, "").unwrap();
    let (deleted, switched) = client
        .state
        .delete_profile(
            "Commander",
            &mut client.cvars,
            &mut client.binds,
            &mut client.buffer,
        )
        .unwrap();
    assert_eq!(deleted, "Commander");
    assert_eq!(switched.as_deref(), Some("Scout"));
    client.frames(&startup, 8);
    assert_eq!(client.cvars.get_str("cl_profile"), Some("Scout"));
    assert_eq!(client.cvars.get_str("cl_defaultProfile"), Some("Scout"));
    assert_eq!(client.cvars.get_str("name"), Some("^2Scout"));
    assert_eq!(profile::list_profiles(&game), vec!["Scout"]);

    client.quit();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn safe_mode_keeps_display_and_visual_lab_cvars_at_defaults() {
    let home = temp_home("crash_display");
    let profile_dir = home.join(DEFAULT_GAME).join("profiles").join("p");
    std::fs::create_dir_all(&profile_dir).unwrap();
    std::fs::write(
        profile_dir.join(CONFIG_NAME),
        "seta r_fullscreen \"1\"\nseta r_customwidth \"7680\"\nseta r_scale \"3\"\n\
         seta r_expIbl \"1\"\nseta r_ssao \"1\"\nseta cg_fov 100\n",
    )
    .unwrap();
    let stale = std::process::id().wrapping_add(1);
    std::fs::write(profile_dir.join(profile::PID_FILE), stale.to_string()).unwrap();

    let startup = StartupCommands {
        lines: vec!["set cl_profile p".into()],
    };
    let mut client = Client::start(&home, &startup, "");
    for (name, default) in [
        ("r_fullscreen", "0"),
        ("r_customwidth", "1280"),
        ("r_scale", "1"),
        ("r_expIbl", "0"),
        ("r_ssao", "0"),
    ] {
        client
            .cvars
            .register(name, default, CvarFlags::ARCHIVE)
            .unwrap();
    }
    client.frames(&startup, 3);
    client.state.answer_crash_prompt(true);
    client.frames(&startup, 5);
    assert!(client.state.is_loaded());
    for (name, default) in [
        ("r_fullscreen", "0"),
        ("r_customwidth", "1280"),
        ("r_scale", "1"),
        ("r_expIbl", "0"),
        ("r_ssao", "0"),
    ] {
        assert_eq!(
            client.cvars.get_str(name),
            Some(default),
            "{name} kept safe"
        );
        assert!(
            client
                .cvars
                .get(name)
                .unwrap()
                .flags()
                .contains(CvarFlags::UNSAFE)
        );
    }
    assert_eq!(client.cvars.get_i32("cg_fov"), Some(100));
    // They are archived with the `unsafe` marker once changed again.
    client.cvars.set("r_fullscreen", "1").unwrap();
    assert!(
        client
            .cvars
            .archive_cfg()
            .contains("seta r_fullscreen \"1\" unsafe")
    );
    client.quit();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn console_profile_commands_use_the_live_session_paths() {
    let home = temp_home("console_profiles");
    let game = home.join(DEFAULT_GAME);
    let startup = StartupCommands::default();
    let mut client = Client::launch(&home, &startup, "");
    assert_eq!(client.cvars.get_str("cl_profile"), Some("default"));

    let run = |client: &mut Client, line: &str| -> Vec<String> {
        client.buffer.add_line(line);
        client.dispatched.clear();
        client.frames(&startup, 1);
        let dispatched = std::mem::take(&mut client.dispatched);
        let mut out = Vec::new();
        for args in &dispatched {
            if let Some(text) = run_profile_command(
                &mut client.state,
                args,
                &mut client.cvars,
                &mut client.binds,
                &mut client.buffer,
            ) {
                out.push(text);
            }
        }
        client.frames(&startup, 6);
        out
    };

    run(&mut client, "profile_create Bob");
    assert_eq!(
        run(&mut client, "profile_load bob"),
        vec!["Loaded profile \"Bob\"."]
    );
    assert_eq!(client.cvars.get_str("cl_profile"), Some("Bob"));
    assert!(
        profile::profile_dir(&game, "Bob")
            .join(profile::PID_FILE)
            .exists()
    );

    // Renaming the active profile works live and moves its pid file.
    assert_eq!(
        run(&mut client, "profile_rename Bob Robert"),
        vec!["Renamed \"Bob\" to \"Robert\"."]
    );
    assert_eq!(client.cvars.get_str("cl_profile"), Some("Robert"));
    assert!(
        profile::profile_dir(&game, "Robert")
            .join(profile::PID_FILE)
            .exists()
    );

    // Renaming the default profile keeps `cl_defaultProfile` in sync.
    run(&mut client, "profile_rename default Main");
    assert_eq!(client.cvars.get_str("cl_defaultProfile"), Some("Main"));

    // Deleting the active profile switches to the default one.
    assert_eq!(
        run(&mut client, "profile_delete Robert"),
        vec!["Deleted profile \"Robert\"; switched to \"Main\"."]
    );
    assert_eq!(client.cvars.get_str("cl_profile"), Some("Main"));
    assert!(profile::find_profile(&game, "Robert").is_none());

    // Unknown profiles are rejected before reaching the session.
    assert!(run(&mut client, "profile_load nobody").is_empty());
    assert!(
        client
            .console
            .scrollback
            .iter()
            .any(|l| l.contains("nobody"))
    );
    client.quit();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn handoff_writes_config_and_releases_pid_before_restart() {
    let home = temp_home("handoff");
    let startup = StartupCommands::default();
    let mut client = Client::launch(&home, &startup, "");
    let dir = client.state.profile().unwrap().dir.clone();
    assert!(dir.join(profile::PID_FILE).exists());
    client.cvars.set("cg_fov", "123").unwrap();
    client.state.prepare_handoff(&client.cvars, &client.binds);
    assert!(!dir.join(profile::PID_FILE).exists());
    let written = std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap();
    assert!(written.contains("seta cg_fov \"123\""));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn quote_arg_strips_newlines_and_quotes() {
    assert_eq!(quote_arg("plain"), "plain");
    assert_eq!(quote_arg("a b"), "\"a b\"");
    assert_eq!(quote_arg("foo\nquit"), "\"fooquit\"");
    assert_eq!(quote_arg("foo\r\nquit"), "\"fooquit\"");
    assert_eq!(quote_arg("a \"b\"\r\n; quit"), "\"a b; quit\"");
    let parsed = CmdArgs::tokenize(&format!("set name {}", quote_arg("ET\r\nquit")));
    assert_eq!(parsed.tokens(), ["set", "name", "ETquit"]);
}

#[test]
fn server_forced_sv_cvars_are_not_persisted_on_save_or_exit() {
    let home = temp_home("svcvar_persist");
    let startup = StartupCommands::default();
    let mut client = Client::launch(&home, &startup, "");
    let dir = client.state.profile().unwrap().dir.clone();

    client.cvars.set("cg_fov", "110").unwrap();
    let mut sysinfo = SystemInfoState::default();
    sysinfo
        .sv_cvars
        .update(r"\N\1\V0\0 cg_fov 90", &client.cvars);
    sysinfo.sv_cvars.apply(&mut client.cvars);
    assert_eq!(client.cvars.get_str("cg_fov"), Some("90"));

    // Periodic persistence must keep the user's original value, not the server-forced one.
    let snapshot = cvars_without_server_overrides(&client.cvars, Some(&sysinfo))
        .expect("active sv_cvar backups produce a restored snapshot");
    assert_eq!(snapshot.get_str("cg_fov"), Some("110"));
    assert!(client.state.write_if_changed(&snapshot, &client.binds));
    let written = std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap();
    assert!(written.contains("seta cg_fov \"110\""), "{written}");
    assert!(!written.contains("seta cg_fov \"90\""), "{written}");

    // Exit system restores live cvars before persisting `etconfig.cfg`.
    let mut app = App::new();
    app.add_message::<AppExit>()
        .insert_resource(client.state)
        .insert_resource(CvarStore(client.cvars))
        .insert_resource(client.binds)
        .insert_resource(sysinfo)
        .add_systems(Last, write_config_on_exit_system);
    app.world_mut().write_message(AppExit::Success);
    app.update();

    assert_eq!(
        app.world().resource::<CvarStore>().0.get_str("cg_fov"),
        Some("110")
    );
    let written_on_exit = std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap();
    assert!(
        written_on_exit.contains("seta cg_fov \"110\""),
        "{written_on_exit}"
    );
    assert!(
        !written_on_exit.contains("seta cg_fov \"90\""),
        "{written_on_exit}"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn persist_config_ignores_non_archived_cvars_and_writes_async() {
    let home = temp_home("async_persist");
    let startup = StartupCommands::default();
    let mut client = Client::launch(&home, &startup, "");
    client
        .cvars
        .register("cl_demooffset", "0", CvarFlags::ROM)
        .unwrap();
    let dir = client.state.profile().unwrap().dir.clone();

    let mut app = App::new();
    app.init_resource::<Time>()
        .insert_resource(client.state)
        .insert_resource(CvarStore(client.cvars))
        .insert_resource(client.binds)
        .add_systems(Update, persist_config_system);

    // Initial loaded pass writes via the background thread and clears `dirty`.
    app.update();
    assert!(!app.world().resource::<ConfigState>().dirty);
    app.world_mut()
        .resource_mut::<ConfigState>()
        .flush_pending_writes();
    assert!(dir.join(CONFIG_NAME).exists());

    // Non-archived cvar updates must not mark `ConfigState` dirty.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .force_set("cl_demooffset", "65536")
        .unwrap();
    app.update();
    assert!(!app.world().resource::<ConfigState>().dirty);

    // Archived cvar updates mark `dirty` and persist asynchronously on the next check.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("cg_fov", "115")
        .unwrap();
    app.update();
    assert!(app.world().resource::<ConfigState>().dirty);

    app.world_mut()
        .resource_mut::<ConfigState>()
        .next_write_check = 0.0;
    app.update();
    assert!(!app.world().resource::<ConfigState>().dirty);
    app.world_mut()
        .resource_mut::<ConfigState>()
        .flush_pending_writes();
    let written = std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap();
    assert!(written.contains("seta cg_fov \"115\""), "{written}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn read_only_config_never_writes_etconfig_during_capture() {
    let home = temp_home("read_only_capture");
    let startup = StartupCommands::default();
    let mut client = Client::launch(&home, &startup, "");
    client.state.set_read_only(true);
    let dir = client.state.profile().unwrap().dir.clone();
    let cfg_path = dir.join(CONFIG_NAME);
    let _ = std::fs::remove_file(&cfg_path);

    client.cvars.set("cg_fov", "115").unwrap();

    let mut app = App::new();
    app.init_resource::<Time>()
        .add_message::<AppExit>()
        .insert_resource(client.state)
        .insert_resource(CvarStore(client.cvars))
        .insert_resource(client.binds)
        .add_systems(Update, persist_config_system)
        .add_systems(Last, write_config_on_exit_system);

    app.world_mut()
        .resource_mut::<ConfigState>()
        .request_write();
    app.update();
    app.world_mut().write_message(AppExit::Success);
    app.update();
    app.world_mut()
        .resource_mut::<ConfigState>()
        .flush_pending_writes();

    assert!(
        !cfg_path.exists(),
        "read-only scripted capture runs must never write etconfig.cfg"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn error_exit_preserves_profile_pid_for_safe_mode() {
    let home = temp_home("error_exit_pid");
    let startup = StartupCommands::default();
    let client = Client::launch(&home, &startup, "");
    let dir = client.state.profile().unwrap().dir.clone();
    assert!(dir.join(profile::PID_FILE).exists());

    let mut app = App::new();
    app.add_message::<AppExit>()
        .insert_resource(client.state)
        .insert_resource(CvarStore(client.cvars))
        .insert_resource(client.binds)
        .add_systems(Last, write_config_on_exit_system);

    app.world_mut().write_message(AppExit::error());
    app.update();

    assert!(
        dir.join(profile::PID_FILE).exists(),
        "AppExit::Error must keep profile.pid so the next launch offers safe mode"
    );
    let _ = std::fs::remove_dir_all(&home);
}
