use super::*;

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|&v| v.to_owned()).collect()
}

#[test]
fn parses_all_set_variants_arbitrary_cvars_and_ordered_commands() {
    let args = s(&[
        "+set",
        "net_ip",
        "127.0.0.1",
        "+set",
        "net_port",
        "27965",
        "+set",
        "dedicated",
        "1",
        "+seta",
        "sv_maxRate",
        "45000",
        "+sets",
        "timelimit",
        "20",
        "+setu",
        "custom_u",
        "val",
        "+setl",
        "omnibot_enable",
        "1",
        "+set",
        "sv_master1",
        "master1.example.com",
        "+set",
        "sv_master1",
        "2001:db8::1",
        "+set",
        "sv_master2",
        "master2.example.com",
        "+set",
        "sv_master2",
        "",
        "+exec",
        "server.cfg",
        "+vstr",
        "d1",
        "+devmap",
        "oasis",
        "+map_restart",
    ]);
    let parsed = parse_cli_args(&args).expect("parse cli args");

    assert_eq!(
        parsed.config.bind_addr,
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 27965)
    );
    assert_eq!(parsed.config.net_ip.as_deref(), Some("127.0.0.1"));
    assert_eq!(parsed.config.dedicated, 1);
    assert_eq!(parsed.config.sv_max_rate, 45_000);
    assert_eq!(parsed.config.sv_masters[0].as_deref(), Some("2001:db8::1"));
    assert!(parsed.config.sv_masters[1].is_none());

    // Arbitrary mod cvars and all `+set*` flags reach `initial_cvars`.
    let find_cvar = |name: &str| {
        parsed
            .config
            .initial_cvars
            .iter()
            .find(|(k, _, _)| k.eq_ignore_ascii_case(name))
            .cloned()
    };
    assert_eq!(
        find_cvar("timelimit"),
        Some((
            "timelimit".to_owned(),
            "20".to_owned(),
            CvarFlags::SERVERINFO.bits()
        ))
    );
    assert_eq!(
        find_cvar("omnibot_enable"),
        Some((
            "omnibot_enable".to_owned(),
            "1".to_owned(),
            CvarFlags::LATCH.bits()
        ))
    );
    assert_eq!(
        find_cvar("sv_maxRate"),
        Some((
            "sv_maxRate".to_owned(),
            "45000".to_owned(),
            CvarFlags::ARCHIVE.bits()
        ))
    );
    assert_eq!(
        find_cvar("custom_u"),
        Some((
            "custom_u".to_owned(),
            "val".to_owned(),
            CvarFlags::USERINFO.bits()
        ))
    );

    assert_eq!(
        parsed.startup_commands,
        vec![
            StartupCommand::Command("exec server.cfg".to_owned()),
            StartupCommand::Command("vstr d1".to_owned()),
            StartupCommand::Map("oasis".to_owned()),
            StartupCommand::Command("map_restart".to_owned()),
        ]
    );

    // Defaulted paths are never empty.
    assert!(!parsed.config.fs_basepath.as_os_str().is_empty());
    assert!(!parsed.config.fs_homepath.as_os_str().is_empty());
    assert!(!parsed.allow_empty_world);
    assert!(!parsed.show_help);
}

#[test]
fn parses_allow_empty_world_and_help_flags_without_swallowing_into_commands() {
    let default_parsed = parse_cli_args(&s(&["+map", "oasis"])).expect("parse default args");
    assert!(!default_parsed.allow_empty_world);
    assert!(!default_parsed.show_help);

    let opt_in = parse_cli_args(&s(&[
        "+exec",
        "server.cfg",
        "--allow-empty-world",
        "+map",
        "oasis",
        "--help",
    ]))
    .expect("parse opt-in args");
    assert!(opt_in.allow_empty_world);
    assert!(opt_in.show_help);
    assert_eq!(
        opt_in.startup_commands,
        vec![
            StartupCommand::Command("exec server.cfg".to_owned()),
            StartupCommand::Map("oasis".to_owned()),
        ]
    );
    assert!(cli_help_text().contains("--allow-empty-world"));
}

fn unique_temp_dir(label: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("etgold-ded-{label}-{}-{id}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn bind_test_server(temp_dir: &Path) -> DedicatedServer {
    let config = ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        fs_basepath: temp_dir.to_path_buf(),
        fs_homepath: temp_dir.to_path_buf(),
        sv_pure: false,
        ..ServerConfig::default()
    };
    DedicatedServer::bind_with_hosts(
        config,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind test server")
}

#[test]
fn load_startup_map_fails_fast_by_default_and_allows_empty_world_on_opt_in() {
    let dir = unique_temp_dir("missing-map");
    let mut server = bind_test_server(&dir);

    let err = load_startup_map(&mut server, "nonexistent_map", false)
        .expect_err("missing map should fail fast when --allow-empty-world is not set");
    let msg = err.to_string();
    assert!(msg.contains("nonexistent_map"));
    assert!(msg.contains("--allow-empty-world"));
    assert!(server.map_name().is_empty());

    load_startup_map(&mut server, "nonexistent_map", true)
        .expect("missing map should fall back to empty world with --allow-empty-world");
    assert_eq!(server.map_name(), "nonexistent_map");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tick_pacing_deadline_avoids_cumulative_drift_and_overrun_sleep() {
    assert_eq!(tick_step_for_fps(20), (Duration::from_millis(50), 50));
    assert_eq!(tick_step_for_fps(125), (Duration::from_millis(8), 8));
    assert_eq!(tick_step_for_fps(0), (Duration::from_millis(100), 100));
    assert_eq!(tick_step_for_fps(500), (Duration::from_millis(8), 8));

    let t0 = Instant::now();
    let frame_dur = Duration::from_millis(50);

    // Normal frame: 5 ms of work leaves 45 ms until deadline.
    let (d1, sleep1) = step_tick_deadline(t0, frame_dur, t0 + Duration::from_millis(5));
    assert_eq!(d1, t0 + Duration::from_millis(50));
    assert_eq!(sleep1, Some(Duration::from_millis(45)));

    // OS oversleeps by 2 ms (wakes at 52 ms, does 5 ms work -> 57 ms); deadline still lands on
    // the exact t0 + 100 ms grid rather than drifting to t0 + 107 ms.
    let (d2, sleep2) = step_tick_deadline(d1, frame_dur, t0 + Duration::from_millis(57));
    assert_eq!(d2, t0 + Duration::from_millis(100));
    assert_eq!(sleep2, Some(Duration::from_millis(43)));

    // Overrun frame (70 ms > 50 ms): never sleeps (not even 1 ms), catches up next frame.
    let (d3, sleep3) = step_tick_deadline(t0, frame_dur, t0 + Duration::from_millis(70));
    assert_eq!(d3, t0 + Duration::from_millis(50));
    assert_eq!(sleep3, None);
    let (d4, sleep4) = step_tick_deadline(d3, frame_dur, t0 + Duration::from_millis(75));
    assert_eq!(d4, t0 + Duration::from_millis(100));
    assert_eq!(sleep4, Some(Duration::from_millis(25)));

    // Host stall > MAX_CATCHUP_TICKS (5 * 50 ms = 250 ms) resyncs deadline to `now`.
    let stall_now = t0 + Duration::from_millis(500);
    let (d5, sleep5) = step_tick_deadline(t0, frame_dur, stall_now);
    assert_eq!(d5, stall_now);
    assert_eq!(sleep5, None);
}

#[test]
fn effective_sv_fps_tracks_classic_cvars_and_native_mode() {
    let dir = unique_temp_dir("sv-fps");
    let mut server = bind_test_server(&dir);

    assert_eq!(effective_sv_fps(&server), DEFAULT_SV_FPS);
    let _ = server.execute_console_command("set sv_fps 40", Instant::now());
    assert_eq!(effective_sv_fps(&server), 40);

    let _ = server.execute_console_command("set sv_fps 500", Instant::now());
    assert_eq!(effective_sv_fps(&server), 125);
    let _ = server.execute_console_command("set sv_fps 2", Instant::now());
    assert_eq!(effective_sv_fps(&server), 10);

    // Native maps always force NATIVE_SV_FPS (20 Hz).
    server
        .load_map_with_world(
            &MapDescriptor::native_world("native_test"),
            Box::new(etgold_physics::IbspCollisionWorld::empty()),
        )
        .expect("load native world");
    assert_eq!(effective_sv_fps(&server), NATIVE_SV_FPS);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn default_sv_max_rate_is_unlimited_and_cli_or_console_override_is_enforced() {
    let default_parsed = parse_cli_args(&s(&["+map", "ironvalley"])).expect("parse default args");
    assert_eq!(
        default_parsed.config.sv_max_rate,
        etgold_server::DEFAULT_SV_MAX_RATE
    );
    assert_eq!(default_parsed.config.sv_max_rate, 0);

    let capped_parsed = parse_cli_args(&s(&["+set", "sv_maxRate", "25000", "+map", "oasis"]))
        .expect("parse capped sv_maxRate");
    assert_eq!(capped_parsed.config.sv_max_rate, 25_000);

    let dir = unique_temp_dir("sv-maxrate");
    let mut server = bind_test_server(&dir);
    assert_eq!(server.cvars().get_i32("sv_maxRate"), Some(0));

    let _ = server.execute_console_command("set sv_maxRate 25000", Instant::now());
    assert_eq!(server.cvars().get_i32("sv_maxRate"), Some(25_000));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn non_blocking_log_writer_flushes_on_clean_exit_and_drops_when_full() {
    use std::sync::Mutex;

    struct SharedSink(Arc<Mutex<Vec<u8>>>);

    impl io::Write for SharedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("lock sink").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let buf = Arc::new(Mutex::new(Vec::new()));
    let (writer, mut guard) = NonBlockingLogGuard::spawn(SharedSink(Arc::clone(&buf)), 8);
    for i in 0..3 {
        let mut w = writer.make_writer();
        writeln!(w, "line {i}").expect("write line");
    }
    guard.flush();
    let after_flush = String::from_utf8(buf.lock().expect("lock").clone()).expect("utf8");
    assert!(after_flush.contains("line 0\n"));
    assert!(after_flush.contains("line 1\n"));
    assert!(after_flush.contains("line 2\n"));
    assert_eq!(writer.dropped_count(), 0);

    {
        let mut w = writer.make_writer();
        writeln!(w, "line 3").expect("write final line");
    }
    guard.shutdown();
    let after_shutdown = String::from_utf8(buf.lock().expect("lock").clone()).expect("utf8");
    assert!(after_shutdown.contains("line 3\n"));

    // Backpressure test: block the background thread on the first write, fill capacity=2,
    // then verify excess writes drop immediately with the drop counter instead of blocking.
    struct BlockedSink {
        started_tx: Option<mpsc::Sender<()>>,
        gate_rx: Option<mpsc::Receiver<()>>,
        out: Arc<Mutex<Vec<u8>>>,
    }

    impl io::Write for BlockedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(tx) = self.started_tx.take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.gate_rx.take() {
                let _ = rx.recv();
            }
            self.out.lock().expect("lock out").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let (gate_tx, gate_rx) = mpsc::channel();
    let blocked_out = Arc::new(Mutex::new(Vec::new()));
    let (bw, mut bguard) = NonBlockingLogGuard::spawn(
        BlockedSink {
            started_tx: Some(started_tx),
            gate_rx: Some(gate_rx),
            out: Arc::clone(&blocked_out),
        },
        2,
    );

    {
        let mut w = bw.make_writer();
        writeln!(w, "first").expect("write first");
    }
    started_rx.recv().expect("background thread entered sink");

    // Channel capacity is 2: next 2 lines enqueue, remaining 5 drop without stalling.
    for i in 0..7 {
        let mut w = bw.make_writer();
        writeln!(w, "queued-or-dropped {i}").expect("write");
    }
    assert_eq!(bw.dropped_count(), 5);

    gate_tx.send(()).expect("release sink gate");
    bguard.shutdown();

    let text = String::from_utf8(blocked_out.lock().expect("lock").clone()).expect("utf8");
    assert!(text.contains("first\n"));
    assert!(text.contains("queued-or-dropped 0\n"));
    assert!(text.contains("queued-or-dropped 1\n"));
    assert!(!text.contains("queued-or-dropped 2\n"));
    assert!(text.contains("dropped 5 log line(s)"));
}
