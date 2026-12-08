use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use super::*;

#[test]
fn version_info_text() {
    let lines = version_info_lines(Some("GeForce (Vulkan)"));
    assert_eq!(lines.len(), 4);
    assert!(lines[0].starts_with(&format!("Client: ETGold {CLIENT_VERSION} ")));
    assert_eq!(lines[1], "Masked as: ET 2.60b linux-i386 (protocol 84)");
    assert!(lines[2].starts_with("Built: "));
    assert_eq!(lines[3], "GPU: GeForce (Vulkan)");
    assert_eq!(version_info_lines(None)[3], "GPU: unknown");
    let (_, args) = opener_command("/home/p/.etgold");
    assert_eq!(args, vec!["/home/p/.etgold"]);

    let hw = crate::hardware_profile::HardwareVersionSummary {
        adapter: "AMD Radeon RX 6700 XT (Vulkan)".to_owned(),
        backend: "Vulkan".to_owned(),
        tier: crate::hardware_profile::HardwareTier::High,
        recommendation_summary: "ET Gold (full quality)".to_owned(),
    };
    let extended = version_info_lines_with_hardware(None, Some(&hw), Some("custom"));
    assert_eq!(extended.len(), 6);
    assert_eq!(extended[3], "GPU: AMD Radeon RX 6700 XT (Vulkan)");
    assert_eq!(
        extended[4],
        "Hardware Tier: High [Vulkan] — ET Gold (full quality)"
    );
    assert_eq!(extended[5], "Graphics Preset: Custom");
}

#[test]
fn update_cvars_default_to_off_and_the_canonical_repository() {
    let mut reg = CvarRegistry::new();
    register_update_cvars(&mut reg);
    assert_eq!(reg.get_bool("com_updatecheck"), Some(false));
    assert_eq!(reg.get_str("com_updatefeed"), Some(DEFAULT_REPOSITORY_URL));
    assert_eq!(
        DEFAULT_REPOSITORY_URL,
        "https://github.com/krazyjakee/etgold"
    );
    assert!(
        reg.get("com_updateavailable")
            .unwrap()
            .flags()
            .contains(CvarFlags::ROM)
    );
    assert!(!automatic_updates_allowed(), "never in unit tests");
}

#[test]
fn feed_values_name_a_release_repository() {
    let github = Releases::github(CLIENT_VERSION);
    assert_eq!(releases_from_feed("").unwrap(), github);
    assert_eq!(releases_from_feed(DEFAULT_REPOSITORY_URL).unwrap(), github);
    // Retired `etgold-update.txt` feeds (archived in old etconfig.cfg files) migrate.
    let retired = "http://10.0.0.2:3030/o/r/releases/download/latest/etgold-update.txt";
    assert_eq!(releases_from_feed(retired).unwrap(), github);
    assert_eq!(
        releases_from_feed("http://10.0.0.2:3030/o/r/releases/latest")
            .unwrap()
            .repository_url(),
        "http://10.0.0.2:3030/o/r"
    );
    assert_eq!(
        releases_from_feed("https://github.com/o/r/releases")
            .unwrap()
            .repository_url(),
        "https://github.com/o/r"
    );
    assert!(releases_from_feed("file:///etc/passwd").is_err());
    assert!(releases_from_feed("https://github.com/o").is_err());
}

#[test]
fn console_lines_cover_every_phase() {
    let v = etgold_update::Version::parse("9.9.9").unwrap();
    let manual = Phase::Available {
        version: v,
        install: Install::Manual("Dev build.".to_owned()),
    };
    let lines = phase_console_lines(&manual, "repo", "page");
    assert!(lines[0].contains("ETGold 9.9.9"));
    assert!(lines[1].contains("Dev build.") && lines[1].contains("page"));
    assert!(phase_console_lines(&Phase::Checking, "repo", "page").is_empty());
    assert!(phase_console_lines(&Phase::UpToDate(None), "repo", "page")[0].contains("repo"));
    assert!(
        phase_console_lines(&Phase::Unavailable("offline".to_owned()), "r", "p")[0]
            .contains("offline")
    );
    assert!(session_active(UiScreen::InGame));
    assert!(session_active(UiScreen::Connecting));
    assert!(!session_active(UiScreen::MainMenu));
    assert!(!session_active(UiScreen::ServerBrowser));
}

/// Answers `releases/latest` with a redirect to `tag`, everything else with 404.
fn serve_latest(tag: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            let mut reader = BufReader::new(clone);
            let mut request = String::new();
            let _ = reader.read_line(&mut request);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                line.clear();
            }
            let response = if request.contains("/o/r/releases/latest ") {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: https://github.com/o/r/releases/tag/\
                     {tag}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned()
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });
    origin
}

fn update_app(feed: &str) -> App {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<CvarStore>()
        .init_resource::<ConsoleState>()
        .init_resource::<ConfigState>()
        .add_message::<LocalCommandEvent>()
        .add_plugins(EtUpdatePlugin);
    app.update();
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .force_set("com_updatefeed", feed)
        .unwrap();
    app
}

fn run_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(app) {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
        app.update();
    }
}

fn console_has(app: &App, needle: &str) -> bool {
    app.world()
        .resource::<ConsoleState>()
        .scrollback
        .iter()
        .any(|line| line.contains(needle))
}

#[test]
fn headless_update_command_finds_a_release_on_a_local_server() {
    let origin = serve_latest("v9.9.9");
    let mut app = update_app(&format!("{origin}/o/r"));
    // Startup registered the cvars; the automatic check never runs in tests.
    app.world_mut().resource_mut::<ConfigState>().phase = crate::config::ConfigPhase::Loaded;
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("com_updatecheck", "1")
        .unwrap();
    app.update();
    assert!(app.world().resource::<UpdateState>().auto_done);
    assert_eq!(app.world().resource::<UpdateState>().phase(), Phase::Idle);

    app.world_mut()
        .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
    app.update();
    assert!(console_has(&app, &format!("checking {origin}/o/r")));
    run_until(&mut app, |app| {
        app.world()
            .resource::<CvarStore>()
            .0
            .get_str("com_updateavailable")
            == Some("9.9.9")
    });
    assert!(console_has(
        &app,
        "A new version is available: ETGold 9.9.9"
    ));
    let phase = app.world().resource::<UpdateState>().phase();
    // The test binary lives in Cargo's target folder: a developer build updates by hand.
    assert!(
        matches!(
            &phase,
            Phase::Available {
                install: Install::Manual(_),
                ..
            }
        ),
        "{phase:?}"
    );
    assert_eq!(
        app.world().resource::<UpdateState>().release_page(),
        format!("{origin}/o/r/releases/tag/v9.9.9")
    );

    // Nothing downloads, applies or stays open once a match starts.
    app.world_mut().resource_mut::<UpdateState>().dialog_open = true;
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    app.update();
    let state = app.world().resource::<UpdateState>();
    assert!(!state.dialog_open);
    assert!(state.finish(UiScreen::InGame).is_err());
    let mut state = app.world_mut().resource_mut::<UpdateState>();
    assert!(!state.start_download(UiScreen::InGame));
}

#[test]
fn scripted_update_dialog_waits_for_the_main_menu_and_never_installs_a_dev_build() {
    assert_eq!(
        ScriptedUpdateDialog::from_arg(" Download "),
        Some(ScriptedUpdateDialog::Download)
    );
    assert_eq!(
        ScriptedUpdateDialog::from_arg("open"),
        Some(ScriptedUpdateDialog::Open)
    );
    assert_eq!(ScriptedUpdateDialog::from_arg("restart"), None);

    let origin = serve_latest("v9.9.9");
    let mut app = update_app(&format!("{origin}/o/r"));
    app.insert_resource(ScriptedUpdateDialog::Download);
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    app.world_mut()
        .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
    run_until(&mut app, |app| {
        app.world()
            .resource::<UpdateState>()
            .phase()
            .version()
            .is_some()
    });
    // A match is running: the update is announced on the console only.
    for _ in 0..3 {
        app.update();
    }
    assert!(!app.world().resource::<UpdateState>().dialog_open);

    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::MainMenu);
    app.update();
    app.update();
    let state = app.world().resource::<UpdateState>();
    assert!(state.dialog_open);
    // The test binary is a Cargo developer build: offered for a manual install only, so
    // the scripted download never starts and nothing is replaced.
    assert!(
        matches!(
            state.phase(),
            Phase::Available {
                install: Install::Manual(_),
                ..
            }
        ),
        "{:?}",
        state.phase()
    );
}

#[test]
fn headless_update_command_reports_up_to_date_and_unreachable_repositories() {
    let origin = serve_latest("v0.0.1");
    let mut app = update_app(&format!("{origin}/o/r"));
    app.world_mut()
        .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
    run_until(&mut app, |app| console_has(app, "is up to date"));
    assert_eq!(
        app.world()
            .resource::<CvarStore>()
            .0
            .get_str("com_updateavailable"),
        Some("")
    );

    // An unreachable repository is a reported failure, never a crash.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .force_set("com_updatefeed", &format!("{closed}/o/r"))
        .unwrap();
    app.world_mut()
        .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
    run_until(&mut app, |app| console_has(app, "check failed"));

    // A malformed feed never reaches the network.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .force_set("com_updatefeed", "not a url")
        .unwrap();
    app.world_mut()
        .write_message(LocalCommandEvent(CmdArgs::tokenize("update")));
    app.update();
    assert!(console_has(&app, "com_updatefeed:"));
}
