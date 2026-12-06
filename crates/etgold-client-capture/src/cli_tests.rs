use super::*;

fn parse(args: &[&str]) -> LaunchArgs {
    parse_launch_args_from(args.iter().map(|s| (*s).to_owned()))
}

#[test]
fn plus_commands_become_console_lines() {
    let args = parse(&[
        "+set",
        "name",
        "Foo",
        "--et-dir",
        "/opt/et",
        "+exec",
        "my.cfg",
        "+connect",
        "host:27960",
        "+set",
        "cl_note",
        "two words",
    ]);
    assert_eq!(args.et_dir, Some(PathBuf::from("/opt/et")));
    assert_eq!(
        args.console_lines,
        vec![
            "set name Foo",
            "exec my.cfg",
            "connect host:27960",
            "set cl_note \"two words\"",
        ]
    );

    let startup = StartupCommands {
        lines: args.console_lines,
    };
    assert_eq!(startup.variable("cl_note").as_deref(), Some("two words"));
    assert_eq!(
        startup.commands(),
        vec!["exec my.cfg", "connect host:27960"]
    );
}

#[test]
fn dash_words_inside_plus_commands_are_arguments() {
    let args = parse(&[
        "+set", "name", "--Pro--", "+set", "password", "--secret", "+set", "cl_note", "-h", "-V",
        "--help", "--map", "oasis",
    ]);
    assert_eq!(args.early_action, None);
    assert_eq!(
        args.console_lines,
        vec![
            "set name --Pro--",
            "set password --secret",
            "set cl_note -h -V --help"
        ]
    );
    // Known flags still work after a `+` command.
    assert_eq!(args.map.as_deref(), Some("oasis"));
    // Before any `+` command they are CLI flags.
    assert_eq!(
        parse(&["--bogus", "+set", "name", "x"]).early_action,
        Some(CliEarlyAction::UnknownFlag("--bogus".to_owned()))
    );
    assert_eq!(parse(&["-h"]).early_action, Some(CliEarlyAction::ShowHelp));
}

#[test]
fn set_fs_basepath_on_the_command_line_picks_the_mount() {
    let startup = StartupCommands {
        lines: vec!["set fs_basepath \"/opt/et data\"".to_owned()],
    };
    assert_eq!(
        resolve_base_path(None, &startup, Some("/env/et".to_owned())),
        Some(PathBuf::from("/opt/et data"))
    );
    // `--et-dir` wins, then `+set fs_basepath`, then `ETGOLD_ET_DIR`.
    assert_eq!(
        resolve_base_path(Some(PathBuf::from("/flag")), &startup, None),
        Some(PathBuf::from("/flag"))
    );
    let none = StartupCommands::default();
    assert_eq!(
        resolve_base_path(None, &none, Some(" /env/et ".to_owned())),
        Some(PathBuf::from("/env/et"))
    );
    let blank = StartupCommands {
        lines: vec!["set fs_basepath \"\"".to_owned()],
    };
    assert_eq!(resolve_base_path(None, &blank, Some(String::new())), None);
}

#[test]
fn et_urls_become_connect_lines() {
    let args = parse(&["+set", "name", "Foo", "et://example.org:27961"]);
    assert_eq!(
        args.console_lines,
        vec!["set name Foo", "connect \"et://example.org:27961\""]
    );
    let args = parse(&["+connect", "et://example.org"]);
    assert_eq!(args.console_lines, vec!["connect et://example.org"]);
}

#[test]
fn plain_words_before_any_plus_command_are_ignored() {
    let args = parse(&["stray", "--map", "oasis", "+", "+map_restart"]);
    assert_eq!(args.map.as_deref(), Some("oasis"));
    assert_eq!(args.console_lines, vec!["map_restart"]);
}

#[test]
fn parses_screenshot_screen_window_and_benchmark_flags() {
    let args = parse(&[
        "--screenshot",
        "/tmp/main.png",
        "--screenshot-screen",
        "main",
        "--screenshot-meta",
        "/tmp/main.meta.json",
        "--screenshot-delay-secs",
        "2.0",
        "--screenshot-frames",
        "30",
        "--width",
        "2560",
        "--height",
        "1080",
        "--benchmark-frames",
        "300",
        "--benchmark-out",
        "/tmp/bench.json",
        "--preset",
        "classic",
    ]);
    assert_eq!(args.screenshot_path, Some(PathBuf::from("/tmp/main.png")));
    assert_eq!(args.screenshot_screen, Some(ScreenshotScreen::Main));
    assert_eq!(
        args.screenshot_meta_path,
        Some(PathBuf::from("/tmp/main.meta.json"))
    );
    assert_eq!(args.screenshot_delay_secs, Some(2.0));
    assert_eq!(args.screenshot_frames, Some(30));
    assert_eq!(args.window_width, Some(2560));
    assert_eq!(args.window_height, Some(1080));
    assert_eq!(args.benchmark_frames, Some(300));
    assert_eq!(args.benchmark_out, Some(PathBuf::from("/tmp/bench.json")));
    assert_eq!(args.preset, VisualPreset::Classic);
    assert!(args.preset_explicit);

    let startup = StartupCommands {
        lines: vec![
            "set r_mode -1".to_owned(),
            "set r_customwidth 1920".to_owned(),
            "set r_customheight 1080".to_owned(),
        ],
    };
    assert_eq!(resolve_initial_window_size(&args, &startup), (2560, 1080));
    let plain = parse(&[]);
    assert!(!plain.preset_explicit);
    assert_eq!(resolve_initial_window_size(&plain, &startup), (1920, 1080));
}

#[test]
fn initial_window_present_mode_follows_startup_swap_interval() {
    // The default `r_swapInterval 0` window starts without vsync, matching what
    // `apply_swap_interval_system` applies, so frame 1 doesn't reconfigure the swapchain.
    let none = StartupCommands { lines: Vec::new() };
    assert_eq!(initial_present_mode(&none), PresentMode::AutoNoVsync);
    let vsync = StartupCommands {
        lines: vec!["set r_swapInterval 1".to_owned()],
    };
    assert_eq!(initial_present_mode(&vsync), PresentMode::Fifo);
    let adaptive = StartupCommands {
        lines: vec!["set r_swapInterval -1".to_owned()],
    };
    assert_eq!(initial_present_mode(&adaptive), PresentMode::AutoVsync);
}

#[test]
fn cli_help_version_and_unknown_flags_trigger_early_action() {
    assert_eq!(
        parse(&["--help"]).early_action,
        Some(CliEarlyAction::ShowHelp)
    );
    assert_eq!(parse(&["-h"]).early_action, Some(CliEarlyAction::ShowHelp));
    assert_eq!(
        parse(&["--version"]).early_action,
        Some(CliEarlyAction::ShowVersion)
    );
    assert_eq!(
        parse(&["-V"]).early_action,
        Some(CliEarlyAction::ShowVersion)
    );
    assert_eq!(
        parse(&["--bogus-flag"]).early_action,
        Some(CliEarlyAction::UnknownFlag("--bogus-flag".to_owned()))
    );
    assert!(cli_version_text().starts_with("ETGold "));
    assert!(cli_help_text().contains("--version"));
    assert!(cli_help_text().contains("--connect"));
    assert!(cli_help_text().contains("et://"));
}

#[test]
fn parses_connect_and_offline_preview_flags() {
    let args = parse(&[
        "--connect",
        "127.0.0.1:27969",
        "--cam-pos",
        "10,20,30",
        "--cam-look",
        "40,50,60",
        "--screenshot",
        "/tmp/shot.png",
        "--no-preview-scripted-entities",
    ]);
    assert_eq!(args.early_action, None);
    assert_eq!(args.console_lines, vec!["connect 127.0.0.1:27969"]);
    assert!(args.launches_map_or_demo());
    assert_eq!(args.cam_pos_et, Some(glam::Vec3::new(10.0, 20.0, 30.0)));
    assert_eq!(args.cam_look_et, Some(glam::Vec3::new(40.0, 50.0, 60.0)));
    assert_eq!(args.preview_scripted_entities, Some(false));

    let enabled = parse(&["--preview-scripted-entities"]);
    assert_eq!(enabled.preview_scripted_entities, Some(true));
}

#[test]
fn parses_scene_flags_and_merges_plan_defaults() {
    let args = parse(&[
        "--scene",
        "scenes/wall.toml",
        "--scene-out",
        "/tmp/scene_out",
        "+set",
        "fs_homepath",
        "/tmp/hp",
    ]);
    assert_eq!(args.early_action, None);
    assert_eq!(args.scene_path, Some(PathBuf::from("scenes/wall.toml")));
    assert_eq!(args.scene_out, Some(PathBuf::from("/tmp/scene_out")));

    let missing = parse(&["--scene"]);
    assert!(matches!(
        missing.early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));

    let plan = etgold_cgame::ScenePlan::parse_str(
        r#"
map = "oasis"
preset = "classic"
width = 1600
height = 900
out = "target/scenes/from_toml"
cvars = { cg_draw2D = 0, s_volume = 0 }

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .expect("valid scene");

    // CLI `--scene-out` beats TOML `out`; without CLI, TOML `out` wins.
    assert_eq!(
        resolve_scene_out_dir(
            std::path::Path::new("scenes/wall.toml"),
            &plan,
            args.scene_out.as_deref()
        ),
        PathBuf::from("/tmp/scene_out")
    );
    assert_eq!(
        resolve_scene_out_dir(std::path::Path::new("scenes/wall.toml"), &plan, None),
        PathBuf::from("target/scenes/from_toml")
    );

    let mut merged = args;
    apply_scene_plan_to_launch(&mut merged, &plan);
    assert_eq!(merged.preset, VisualPreset::Classic);
    assert!(merged.preset_explicit);
    assert_eq!(merged.window_width, Some(1600));
    assert_eq!(merged.window_height, Some(900));

    // Explicit CLI `--preset` and `--width` take precedence over TOML defaults.
    let mut cli_override = parse(&["--preset", "etgold", "--width", "1920"]);
    apply_scene_plan_to_launch(&mut cli_override, &plan);
    assert_eq!(cli_override.preset, VisualPreset::EtGold);
    assert_eq!(cli_override.window_width, Some(1920));
    assert_eq!(cli_override.window_height, Some(900));

    merged.scene = Some(capture::SceneLaunchConfig {
        source_path: PathBuf::from("scenes/wall.toml"),
        out_dir: PathBuf::from("/tmp/scene_out"),
        plan,
    });
    let lines = initial_startup_lines(&merged);
    assert_eq!(lines[0], "set com_ignorecrash 1");
    assert!(lines.contains(&"set cg_draw2D 0".to_owned()));
    assert!(lines.contains(&"set s_volume 0".to_owned()));
    assert_eq!(
        lines.last().map(String::as_str),
        Some("set fs_homepath /tmp/hp")
    );
}

#[test]
fn parses_capture_time_flags_and_enforces_cli_precedence_over_scene() {
    let frozen = parse(&["--time-ms", "12000", "--seed", "7"]);
    assert_eq!(frozen.early_action, None);
    assert_eq!(frozen.time_ms, Some(12_000));
    assert_eq!(frozen.fixed_step_ms, None);
    assert_eq!(frozen.seed, Some(7));
    assert_eq!(
        resolve_presentation_clock_config(&frozen, None),
        etgold_cgame::SceneTime {
            mode: etgold_cgame::SceneTimeMode::Frozen { ms: 12_000 },
            seed: Some(7),
        }
    );

    let fixed = parse(&["--fixed-step-ms", "16", "--time-ms", "5000", "--seed", "99"]);
    assert_eq!(fixed.early_action, None);
    assert_eq!(
        resolve_presentation_clock_config(&fixed, None),
        etgold_cgame::SceneTime {
            mode: etgold_cgame::SceneTimeMode::FixedStep {
                start_ms: 5_000,
                step_ms: 16,
            },
            seed: Some(99),
        }
    );

    // Scene `[time]` applies when CLI flags are omitted.
    let scene_fixed = etgold_cgame::SceneTime {
        mode: etgold_cgame::SceneTimeMode::FixedStep {
            start_ms: 12_000,
            step_ms: 33,
        },
        seed: Some(7),
    };
    let plain = parse(&[]);
    assert_eq!(
        resolve_presentation_clock_config(&plain, Some(scene_fixed)),
        scene_fixed
    );

    // CLI `--time-ms` alone overrides scene `fixed_step_ms` with `Frozen`, preserving scene seed.
    let cli_freeze = parse(&["--time-ms", "2000"]);
    assert_eq!(
        resolve_presentation_clock_config(&cli_freeze, Some(scene_fixed)),
        etgold_cgame::SceneTime {
            mode: etgold_cgame::SceneTimeMode::Frozen { ms: 2_000 },
            seed: Some(7),
        }
    );

    // CLI `--fixed-step-ms` overrides step while preserving scene `start_ms`; CLI `--seed` wins.
    let cli_step = parse(&["--fixed-step-ms", "16", "--seed", "42"]);
    assert_eq!(
        resolve_presentation_clock_config(&cli_step, Some(scene_fixed)),
        etgold_cgame::SceneTime {
            mode: etgold_cgame::SceneTimeMode::FixedStep {
                start_ms: 12_000,
                step_ms: 16,
            },
            seed: Some(42),
        }
    );

    // Invalid / missing values trigger CliEarlyAction::InvalidArg (exit code 2).
    assert!(matches!(
        parse(&["--time-ms"]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));
    assert!(matches!(
        parse(&["--time-ms", "999999999"]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));
    assert!(matches!(
        parse(&["--fixed-step-ms", "0"]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));
    assert!(matches!(
        parse(&["--fixed-step-ms", "1001"]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));
    assert!(matches!(
        parse(&["--seed", "notanumber"]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));
}

#[test]
fn parses_watch_and_control_flags_and_enforces_local_only_constraints() {
    let watched = parse(&["--scene", "scenes/wall.toml", "--watch"]);
    assert_eq!(watched.early_action, None);
    assert!(watched.watch);
    assert_eq!(watched.control_path, None);
    assert!(initial_startup_lines(&watched).contains(&"set com_ignorecrash 1".to_owned()));

    // Flag order (`--watch` before `--scene`) is accepted.
    let reversed = parse(&["--watch", "--scene", "scenes/wall.toml"]);
    assert_eq!(reversed.early_action, None);
    assert!(reversed.watch);

    // `--watch` without `--scene` fails cleanly with InvalidArg.
    assert!(matches!(
        parse(&["--watch"]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));

    // `--control` without a value fails cleanly.
    assert!(matches!(
        parse(&["--scene", "scenes/wall.toml", "--control"]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));

    // Network URLs and empty paths are rejected (local Unix socket only).
    for bad in [
        "",
        "   ",
        "tcp://127.0.0.1:9000",
        "http://localhost:8080/ctrl",
        "ws://127.0.0.1:9001",
    ] {
        let res = parse(&["--scene", "scenes/wall.toml", "--watch", "--control", bad]);
        assert!(
            matches!(res.early_action, Some(CliEarlyAction::InvalidArg(_))),
            "expected InvalidArg for --control {bad:?}"
        );
    }

    // Local socket path works on Unix (and implies `--watch`); non-Unix rejects cleanly.
    let with_sock = parse(&[
        "--scene",
        "scenes/wall.toml",
        "--control",
        "/tmp/etgold.sock",
    ]);
    #[cfg(unix)]
    {
        assert_eq!(with_sock.early_action, None);
        assert!(with_sock.watch);
        assert_eq!(
            with_sock.control_path,
            Some(PathBuf::from("/tmp/etgold.sock"))
        );
    }
    #[cfg(not(unix))]
    assert!(matches!(
        with_sock.early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));
}

#[test]
fn parses_timedemo_cli_flag_and_queues_startup_commands() {
    let args = parse(&["--timedemo", "native128.dm_84"]);
    assert_eq!(args.early_action, None);
    assert_eq!(args.timedemo.as_deref(), Some("native128.dm_84"));
    assert_eq!(
        args.console_lines,
        vec!["timedemo 1", "demo native128.dm_84"]
    );
    assert!(args.launches_map_or_demo());
    let lines = initial_startup_lines(&args);
    assert_eq!(
        lines,
        vec![
            "set com_ignorecrash 1",
            "timedemo 1",
            "demo native128.dm_84"
        ]
    );
    assert!(cli_help_text().contains("--timedemo"));

    // Demo paths containing spaces are properly quoted.
    let spaced = parse(&["--timedemo", "my bench.dm_84"]);
    assert_eq!(
        spaced.console_lines,
        vec!["timedemo 1", "demo \"my bench.dm_84\""]
    );

    // Missing or blank demo argument triggers InvalidArg.
    assert!(matches!(
        parse(&["--timedemo"]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));
    assert!(matches!(
        parse(&["--timedemo", "   "]).early_action,
        Some(CliEarlyAction::InvalidArg(_))
    ));
}

#[test]
fn task_pool_sizing_reserves_compute_and_scales_async_across_core_counts() {
    let cases = [
        (1, 1, 1, 1),
        (2, 1, 1, 2),
        (4, 1, 2, 2),
        (8, 2, 4, 3),
        (16, 2, 4, 11),
        (32, 2, 4, 16),
    ];
    for (cores, expected_io, expected_compute, expected_async) in cases {
        let sizing = compute_task_pool_sizing(cores);
        assert_eq!(
            sizing,
            TaskPoolSizing {
                io_threads: expected_io,
                compute_threads: expected_compute,
                async_compute_threads: expected_async,
            },
            "unexpected sizing for {cores} cores"
        );
        assert!(sizing.compute_threads >= 1);
        assert!(sizing.compute_threads <= MAX_COMPUTE_TASK_POOL_THREADS);
        if cores >= 4 {
            assert!(sizing.compute_threads >= 2);
        }
        if cores >= 2 {
            assert!(sizing.async_compute_threads >= 2);
        }
        if cores >= 8 {
            assert!(sizing.compute_threads + sizing.async_compute_threads < cores);
        }
        let opts = build_task_pool_options(cores);
        assert_eq!(opts.io.min_threads, expected_io);
        assert_eq!(opts.io.max_threads, expected_io);
        assert_eq!(opts.compute.min_threads, expected_compute);
        assert_eq!(opts.compute.max_threads, expected_compute);
        assert_eq!(opts.async_compute.min_threads, expected_async);
        assert_eq!(opts.async_compute.max_threads, expected_async);
    }
    assert!(
        compute_task_pool_sizing(8).async_compute_threads
            < compute_task_pool_sizing(16).async_compute_threads
    );
    assert!(
        compute_task_pool_sizing(16).async_compute_threads
            < compute_task_pool_sizing(32).async_compute_threads
    );
}

#[test]
fn launches_map_or_demo_recognizes_democlip_and_other_launch_commands() {
    let democlip = parse(&[
        "--et-dir",
        "/opt/et",
        "--width",
        "1920",
        "--height",
        "1080",
        "+set",
        "fs_homepath",
        "/tmp/fresh_home",
        "+set",
        "fs_game",
        "legacy",
        "+democlip",
        "mydemo",
        "0.5",
        "5.0",
        "out_clip",
        "60",
    ]);
    assert_eq!(democlip.early_action, None);
    assert!(democlip.launches_map_or_demo());

    assert!(parse(&["+DEMOCLIP", "mydemo", "0", "1", "clip"]).launches_map_or_demo());
    assert!(parse(&["+demo", "mydemo"]).launches_map_or_demo());
    assert!(parse(&["+map", "oasis"]).launches_map_or_demo());
    assert!(parse(&["+devmap", "goldrush"]).launches_map_or_demo());
    assert!(parse(&["+connect", "127.0.0.1:27960"]).launches_map_or_demo());

    // Non-launch console commands and bare `+democlip` without args do not launch a map or demo.
    assert!(!parse(&["+set", "fs_homepath", "/tmp/fresh_home"]).launches_map_or_demo());
    assert!(!parse(&["+exec", "autoexec.cfg"]).launches_map_or_demo());
    assert!(!parse(&["+democlip"]).launches_map_or_demo());
}
