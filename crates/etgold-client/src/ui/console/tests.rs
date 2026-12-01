use crate::cmd::CommandRegistry;

use super::*;

fn completion_fixture() -> (CvarRegistry, CommandRegistry) {
    use etgold_cvar::CvarFlags;
    let mut cvars = CvarRegistry::new();
    cvars
        .register_f32("cg_hudScale", 1.0, CvarFlags::ARCHIVE)
        .unwrap();
    cvars
        .register_i32("cg_fov", 90, CvarFlags::ARCHIVE)
        .unwrap();
    cvars
        .register_i32("cg_fovMax", 120, CvarFlags::ARCHIVE)
        .unwrap();
    (cvars, CommandRegistry::with_builtins())
}

fn tab(console: &mut ConsoleState, cvars: &CvarRegistry, commands: &CommandRegistry) {
    let ctx = CompletionContext {
        cvars,
        vfs: None,
        commands,
    };
    console.complete_input(&ctx, false, false);
}

#[test]
fn console_completion_and_submission() {
    let mut console = ConsoleState::default();
    let (cvars, commands) = completion_fixture();

    // Tab-complete unique cvar prefix and unique command prefix.
    console.input_line = "cg_hudS".to_owned();
    tab(&mut console, &cvars, &commands);
    assert_eq!(console.input_line, "cg_hudScale ");
    console.input_line = "/unbinda".to_owned();
    tab(&mut console, &cvars, &commands);
    assert_eq!(console.input_line, "/unbindall ");

    // Argument completion through the command's hook.
    console.input_line = "seta cg_hudS".to_owned();
    tab(&mut console, &cvars, &commands);
    assert_eq!(console.input_line, "seta cg_hudScale ");

    // Submission strips the leading slash and records history.
    assert_eq!(
        console.submit_line("  /vstr my_alias; echo \"a;b\" ", false),
        Some("vstr my_alias; echo \"a;b\"".to_owned())
    );
    assert_eq!(console.submit_line("   ", false), None);
    console.history_prev();
    assert!(console.input_line.contains("vstr my_alias"));
}

#[test]
fn tab_cycles_matches_and_lists_cvar_values() {
    let mut console = ConsoleState::default();
    let (cvars, commands) = completion_fixture();
    let ctx = CompletionContext {
        cvars: &cvars,
        vfs: None,
        commands: &commands,
    };

    console.input_line = "bind MOU".to_owned();
    console.complete_input(&ctx, false, false);
    assert_eq!(console.input_line, "bind MOUSE");
    // MOUSE1..MOUSE16, in numeric order.
    let count = console.completion_candidates.len();
    assert!(count >= 5);
    for n in 1..=count {
        console.complete_input(&ctx, false, false);
        assert_eq!(console.input_line, format!("bind MOUSE{n}"));
        assert_eq!(
            console.completion_index,
            Some(n - 1),
            "highlighted candidate"
        );
    }
    console.complete_input(&ctx, false, false);
    assert_eq!(console.input_line, "bind MOUSE1", "wraps around");
    console.complete_input(&ctx, true, false);
    assert_eq!(
        console.input_line,
        format!("bind MOUSE{count}"),
        "Shift+Tab goes back"
    );

    // Editing the line starts a fresh completion.
    console.input_line = "cg_fo".to_owned();
    assert!(!console.completion_active());
    console.complete_input(&ctx, false, false);
    assert_eq!(console.input_line, "cg_fov");
    let listed: Vec<&String> = console.scrollback.iter().rev().take(2).collect();
    assert_eq!(listed[1], "    ^7cg_fov     ^9\"90^9\"");
    assert_eq!(listed[0], "    ^7cg_fovMax  ^9\"120^9\"");
    console.complete_input(&ctx, false, false);
    assert_eq!(console.input_line, "cg_fov");
    console.complete_input(&ctx, false, false);
    assert_eq!(console.input_line, "cg_fovMax");

    // `cvar<space><Tab>` prints value and default.
    console.input_line = "cg_fov ".to_owned();
    console.complete_input(&ctx, false, false);
    assert_eq!(
        console.scrollback.back().map(String::as_str),
        Some("^7\"cg_fov\" is:\"90^7\" ^9default:\"90^9\"")
    );

    // In game, completed commands get a `\` so they are not sent as chat.
    console.input_line = "unbinda".to_owned();
    console.complete_input(&ctx, false, true);
    assert_eq!(console.input_line, "\\unbindall ");
}

#[test]
fn history_survives_restart() {
    let dir = std::env::temp_dir().join(format!("etgold-history-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("profiles/p").join(crate::profile::HISTORY_FILE);

    let mut first = ConsoleState::default();
    first.set_history_file(Some(path.clone()));
    assert!(first.history.is_empty());
    for i in 0..40 {
        first.submit_line(&format!("echo {i}"), false);
    }
    first.submit_line("echo 39", false);
    first.submit_line("/map oasis  ", false);
    assert_eq!(first.history.len(), MAX_HISTORY_LINES);

    let mut second = ConsoleState::default();
    second.set_history_file(Some(path.clone()));
    assert_eq!(second.history, first.history);
    assert_eq!(second.history.first().map(String::as_str), Some("echo 9"));
    second.history_prev();
    assert_eq!(second.input_line, "/map oasis");

    assert_eq!(
        parse_history("a  \n\na\nb\r\nb\nc"),
        vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]
    );
    assert_eq!(history_text(&["x ".to_owned(), "y".to_owned()]), "x\ny\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plain_text_is_chat_while_connected() {
    let mut console = ConsoleState::default();
    assert_eq!(
        console.submit_line("hello; \"world\"", true),
        Some("cmd say \"hello; 'world'\"".to_owned())
    );
    assert_eq!(console.submit_line("\\kill", true), Some("kill".to_owned()));
    assert_eq!(console.submit_line("kill", false), Some("kill".to_owned()));
}

#[test]
fn scrollback_scrolling_keeps_view_while_output_arrives() {
    let mut console = ConsoleState::default();
    console.scrollback.clear();
    for i in 0..10 {
        console.push_line(format!("l{i}"));
    }
    assert_eq!(console.visible_lines(3), vec!["l7", "l8", "l9"]);
    console.scroll_up(4);
    assert_eq!(console.visible_lines(3), vec!["l3", "l4", "l5"]);
    console.push_line("l10");
    assert_eq!(
        console.visible_lines(3),
        vec!["l3", "l4", "l5"],
        "view stays put"
    );
    console.scroll_to_top();
    assert_eq!(console.visible_lines(3), vec!["l0"]);
    console.scroll_down(2);
    assert_eq!(console.visible_lines(3), vec!["l0", "l1", "l2"]);
    console.scroll_to_bottom();
    assert_eq!(console.visible_lines(2), vec!["l9", "l10"]);
    console.submit_line("echo x", false);
    assert_eq!(console.scroll_offset, 0);
}

#[test]
fn toggle_sizes_background_and_console_keys() {
    use ConsoleSize::{Full, Normal, Short};
    assert_eq!(toggle_console(None, false, false), Some(Normal));
    assert_eq!(toggle_console(None, true, false), Some(Short));
    assert_eq!(toggle_console(None, false, true), Some(Full));
    assert_eq!(toggle_console(Some(Normal), false, false), None);
    assert_eq!(
        toggle_console(Some(Normal), true, false),
        Some(Short),
        "resize"
    );
    assert_eq!(toggle_console(Some(Short), true, false), None);
    assert_eq!(toggle_console(Some(Short), false, true), Some(Full));
    assert_eq!(toggle_console(Some(Full), false, true), None);

    assert_eq!(Full.fraction(0.5, 1000.0, 15.0), 1.0);
    assert_eq!(Normal.fraction(0.5, 1000.0, 15.0), 0.5);
    let short = Short.fraction(0.5, 1000.0, 15.0);
    assert!((short - 0.152).abs() < 1e-4);
    assert_eq!(
        Normal.fraction(0.05, 1000.0, 15.0),
        short,
        "clamped to the short size"
    );

    assert_eq!(
        parse_console_background("0.2 0.2 0.2 0.8"),
        Some(egui::Color32::from_rgba_unmultiplied(51, 51, 51, 204))
    );
    assert_eq!(parse_console_background(""), None);
    assert_eq!(parse_console_background("1 x 0"), None);

    assert_eq!(
        parse_console_keys(DEFAULT_CONSOLE_KEYS),
        vec![KeyCode::Backquote]
    );
    assert_eq!(
        parse_console_keys("F1 0x7e bogus"),
        vec![KeyCode::F1, KeyCode::Backquote]
    );
}

#[test]
fn notify_lines_expire_after_notify_time() {
    let mut console = ConsoleState::default();
    assert!(
        console.notify_lines(0.0, 7.0, 4).is_empty(),
        "banner is not notify text"
    );
    console.now = 10.0;
    console.push_line("^2first");
    console.now = 12.0;
    console.print_text("second\nthird\n");
    console.print_text("[skipnotify]hidden");

    assert_eq!(
        console.notify_lines(12.5, 3.0, 4),
        vec!["^2first", "second", "third"]
    );
    // Only the last `con_numNotifies` lines are candidates.
    assert_eq!(console.notify_lines(12.5, 3.0, 2), vec!["second", "third"]);
    // `first` expires after con_notifytime seconds, the rest a bit later.
    assert_eq!(console.notify_lines(13.5, 3.0, 4), vec!["second", "third"]);
    assert!(console.notify_lines(15.0, 3.0, 4).is_empty());
    assert_eq!(
        console.scrollback.back().map(String::as_str),
        Some("hidden")
    );

    console.clear_notify();
    assert!(console.notify_lines(12.5, 3.0, 4).is_empty());
}

#[test]
fn expired_notify_lines_are_popped() {
    let mut console = ConsoleState {
        now: 10.0,
        ..ConsoleState::default()
    };
    console.push_line("first");
    console.now = 12.0;
    console.push_line("second");
    assert!(!console.prune_notify(12.5, 3.0));
    assert_eq!(console.notify.len(), 2);
    let generation = console.generation();
    assert!(console.prune_notify(13.0, 3.0));
    assert_eq!(console.notify_lines(13.0, 3.0, 4), vec!["second"]);
    assert_eq!(console.notify.len(), 1);
    assert_ne!(console.generation(), generation);
    assert!(console.prune_notify(15.0, 3.0));
    assert!(
        console.notify.is_empty(),
        "idle queue empties (overlay early-out)"
    );
}

#[test]
fn console_keys_parse_once_per_cvar_generation() {
    let mut reg = CvarRegistry::new();
    let _ = reg.register("cl_consoleKeys", "F12", etgold_cvar::CvarFlags::ARCHIVE);
    let mut cache = ConsoleKeysCache::default();
    assert_eq!(cache.get(Some(&reg)), [KeyCode::F12]);
    let parsed_ptr = cache.keys.as_ptr();
    assert_eq!(cache.get(Some(&reg)), [KeyCode::F12]);
    assert_eq!(cache.keys.as_ptr(), parsed_ptr, "not re-parsed");
    let _ = reg.set("cl_consoleKeys", "F11");
    assert_eq!(cache.get(Some(&reg)), [KeyCode::F11]);
    assert_eq!(
        cache.get(None),
        parse_console_keys(DEFAULT_CONSOLE_KEYS).as_slice()
    );
}

#[test]
fn scrollback_cap_plain_text_and_log_sink() {
    let mut console = ConsoleState::default();
    console.scrollback.clear();
    let (tx, rx) = std::sync::mpsc::channel();
    console.log_sink = Some(tx);
    for i in 0..5 {
        console.push_line(format!("^{i}line {i}"));
    }
    console.set_max_lines(3);
    assert_eq!(console.scrollback.len(), 3);
    assert_eq!(console.plain_text(), "line 2\nline 3\nline 4\n");
    assert_eq!(rx.try_iter().count(), 5, "every line reaches the logfile");
    drop(rx);
    console.push_line("after close");
    assert!(console.log_sink.is_none());
}

#[test]
fn sensitive_commands_are_redacted_and_omitted_from_history() {
    assert_eq!(
        redact_sensitive_command("auth login alice hunter2"),
        Some("auth login <redacted>".to_owned())
    );
    assert_eq!(
        redact_sensitive_command("/AUTH LOGIN bob secret"),
        Some("/AUTH LOGIN <redacted>".to_owned())
    );
    assert_eq!(redact_sensitive_command("auth login"), None);
    assert_eq!(
        redact_sensitive_command("rconPassword topsecret"),
        Some("rconPassword <redacted>".to_owned())
    );
    assert_eq!(
        redact_sensitive_command("\\PASSWORD mypass"),
        Some("\\PASSWORD <redacted>".to_owned())
    );
    assert_eq!(
        redact_sensitive_command("/seta rconPassword \"secret pw\""),
        Some("/seta rconPassword <redacted>".to_owned())
    );
    assert_eq!(
        redact_sensitive_command("setu password scrim"),
        Some("setu password <redacted>".to_owned())
    );
    assert_eq!(
        redact_sensitive_command("sets password scrim"),
        Some("sets password <redacted>".to_owned())
    );
    assert_eq!(
        redact_sensitive_command("connect et://1.2.3.4:27960/scrim"),
        Some("connect et://1.2.3.4:27960/<redacted>".to_owned())
    );
    assert_eq!(
        redact_sensitive_command("/connect \"ET://[::1]:27960/pw\""),
        Some("/connect ET://[::1]:27960/<redacted>".to_owned())
    );
    assert_eq!(redact_sensitive_command("connect et://1.2.3.4:27960"), None);
    assert_eq!(
        redact_sensitive_command("echo hi; rconPassword secret"),
        Some("echo hi; rconPassword <redacted>".to_owned())
    );
    assert_eq!(redact_sensitive_command("set name ETPlayer"), None);

    let dir = std::env::temp_dir().join(format!("etgold-redact-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("etl-history");

    let mut console = ConsoleState::default();
    console.set_history_file(Some(path.clone()));
    assert_eq!(
        console.submit_line("echo safe", false),
        Some("echo safe".to_owned())
    );
    assert_eq!(
        console.submit_line("/rconPassword hunter2", false),
        Some("rconPassword hunter2".to_owned())
    );
    assert_eq!(
        console.submit_line("auth login alice s3cr3t", false),
        Some("auth login alice s3cr3t".to_owned())
    );
    assert_eq!(
        console.submit_line("connect et://10.0.0.1:27960/pw123", false),
        Some("connect et://10.0.0.1:27960/pw123".to_owned())
    );

    assert_eq!(console.history, vec!["echo safe".to_owned()]);
    let all_scrollback = console.plain_text();
    assert!(all_scrollback.contains("/rconPassword <redacted>"));
    assert!(all_scrollback.contains("auth login <redacted>"));
    assert!(all_scrollback.contains("connect et://10.0.0.1:27960/<redacted>"));
    assert!(!all_scrollback.contains("hunter2"));
    assert!(!all_scrollback.contains("s3cr3t"));
    assert!(!all_scrollback.contains("pw123"));

    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, "echo safe\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tab_completion_masks_sensitive_cvar_values() {
    use etgold_cvar::CvarFlags;
    let mut cvars = CvarRegistry::new();
    cvars
        .register("rconPassword", "supersecret", CvarFlags::TEMP)
        .unwrap();
    cvars
        .register("password", "scrimpass", CvarFlags::USERINFO)
        .unwrap();
    cvars
        .register("name", "ETPlayer", CvarFlags::ARCHIVE)
        .unwrap();

    let lines = match_lines(
        &[
            "rconPassword".to_owned(),
            "password".to_owned(),
            "name".to_owned(),
        ],
        &cvars,
    );
    assert!(lines[0].contains("<redacted>"));
    assert!(!lines[0].contains("supersecret"));
    assert!(lines[1].contains("<redacted>"));
    assert!(!lines[1].contains("scrimpass"));
    assert!(lines[2].contains("ETPlayer"));
}
