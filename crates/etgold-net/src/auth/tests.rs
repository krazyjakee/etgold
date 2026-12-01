use super::*;

fn temp_home(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("etgold-auth-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn token_storage_round_trip_and_clear() {
    let home = temp_home("token");
    assert_eq!(read_token(&home), None);
    let token = "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6";
    write_token(&home, token).unwrap();
    assert_eq!(read_token(&home).as_deref(), Some(token));
    assert_eq!(token_path(&home).file_name().unwrap(), "cl-token.dat");

    clear_token(&home).unwrap();
    assert_eq!(std::fs::read_to_string(token_path(&home)).unwrap(), "NOP");
    assert_eq!(read_token(&home), None, "NOP is shorter than a token");

    std::fs::write(token_path(&home), "x".repeat(AUTH_TOKEN_SIZE)).unwrap();
    assert_eq!(read_token(&home), None, "oversized tokens are ignored");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn token_file_is_trimmed_validated_and_private() {
    let home = temp_home("token-trim");
    std::fs::create_dir_all(&home).unwrap();
    let token = "0123456789abcdef".repeat(4);
    assert_eq!(token.len(), AUTH_TOKEN_SIZE - 1);
    // C-compatible 64 characters + NUL, or with a line ending: accepted.
    std::fs::write(token_path(&home), format!("{token}\0")).unwrap();
    assert_eq!(read_token(&home).as_deref(), Some(token.as_str()));
    std::fs::write(token_path(&home), format!("{token}\r\n")).unwrap();
    assert_eq!(read_token(&home).as_deref(), Some(token.as_str()));
    // NUL padding doesn't make a 1-byte token valid; control characters are rejected.
    std::fs::write(token_path(&home), format!("x{}", "\0".repeat(30))).unwrap();
    assert_eq!(read_token(&home), None);
    std::fs::write(token_path(&home), "abcdefghij\nklmnopqrstuvwxyz").unwrap();
    assert_eq!(read_token(&home), None);
    std::fs::write(token_path(&home), "x".repeat(4096)).unwrap();
    assert_eq!(read_token(&home), None);
    assert!(write_token(&home, "bad token with spaces 0123456789").is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = token_path(&home);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_token(&home, &token).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "token file must be owner-only");
        clear_token(&home).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn command_arguments_are_sanitized() {
    assert_eq!(login_command("bob"), "login bob");
    assert_eq!(login_command("bo b\r\n;quit\"\0"), "login bobquit");
    assert_eq!(
        login_response_command("r1 ;disconnect\n"),
        "login-response r1disconnect"
    );
    assert_eq!(
        login_command(&"u".repeat(200)).len(),
        "login ".len() + AUTH_USERNAME_SIZE - 1
    );
}

#[test]
fn json_parser_is_structure_aware() {
    let resp = r#"{"error":{"username":"x"},"list":["username","}"],"username":"bob"}"#;
    assert_eq!(json_get_string(resp, "username").as_deref(), Some("bob"));
    assert_eq!(
        json_get_string(r#"{"a":"b","username":5}"#, "username"),
        None,
        "non-string values don't match"
    );
    assert_eq!(
        json_get_string(r#"{"k":"😀 é\n\/"}"#, "k").as_deref(),
        Some("\u{1f600} \u{e9}\n/")
    );
    assert_eq!(
        json_get_string(r#"{"k":"\ud83d"}"#, "k").as_deref(),
        Some("\u{fffd}")
    );
    assert_eq!(
        json_get_string(r#"{"n":-1.5e3,"t":true,"z":null,"k":"v"}"#, "k").as_deref(),
        Some("v")
    );
    // A string value that looks like a key/value pair is not a member.
    assert_eq!(
        json_get_string(
            r#"{"note":"\"username\":\"evil\"","username":"ok"}"#,
            "username"
        )
        .as_deref(),
        Some("ok")
    );
    assert_eq!(json_get_string(r#"["username","x"]"#, "username"), None);
    assert_eq!(
        json_get_string(r#"{"username":"unterminated"#, "username"),
        None
    );
    let deep = format!(
        "{{\"a\":{}1{},\"k\":\"v\"}}",
        "[".repeat(100),
        "]".repeat(100)
    );
    assert_eq!(json_get_string(&deep, "k"), None, "nesting is bounded");
}

#[test]
fn auth_server_must_be_https() {
    assert_eq!(
        validate_auth_server("https://master.etlegacy.com/").unwrap(),
        "https://master.etlegacy.com"
    );
    assert_eq!(
        validate_auth_server("HTTPS://auth.example.org:8443/base").unwrap(),
        "https://auth.example.org:8443/base"
    );
    assert!(validate_auth_server("https://[::1]:443").is_ok());
    for bad in [
        "http://master.etlegacy.com",
        "master.etlegacy.com",
        "https://user:pw@evil.example",
        "https://",
        "https://host:0",
        "https://host:99999",
        "https://ho st",
        "https://host/?x=1",
        "https://ho\u{1}st",
        "ftp://host",
    ] {
        assert!(validate_auth_server(bad).is_err(), "{bad} must be rejected");
        assert!(AuthHttp::new(bad).is_err());
    }
}

#[test]
fn debug_output_redacts_secrets() {
    let action = AuthAction::Login {
        username: "bob".to_owned(),
        password: "hunter2".to_owned(),
    };
    let text = format!("{action:?}");
    assert!(text.contains("bob") && !text.contains("hunter2"), "{text}");
    let state = AuthState {
        server: AUTH_DEFAULT_SERVER.to_owned(),
        token: "secret_token_secret_token".to_owned(),
        username: "bob".to_owned(),
    };
    let text = format!("{state:?}");
    assert!(!text.contains("secret_token"), "{text}");
}

/// Serves one HTTP request on loopback with `response`; returns the base URL and a handle
/// yielding the raw request.
fn one_shot_server(response: String) -> (String, std::thread::JoinHandle<String>) {
    use std::io::Write as _;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            request.extend_from_slice(&buf[..n]);
        }
        let _ = stream.write_all(response.as_bytes());
        String::from_utf8_lossy(&request).into_owned()
    });
    (base, handle)
}

#[test]
fn redirects_are_refused_without_forwarding_the_token() {
    let attacker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    attacker.set_nonblocking(true).unwrap();
    let location = format!("http://{}/steal", attacker.local_addr().unwrap());
    let (base, server) = one_shot_server(format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\
         Connection: close\r\n\r\n"
    ));
    let http = AuthHttp::with_base(base, false);
    let err = http.test_token("tok_tok_tok_tok_tok_tok").unwrap_err();
    assert!(err.to_string().contains("redirect refused"), "{err}");
    let request = server.join().unwrap().to_ascii_lowercase();
    assert!(
        request.contains("x-etl-key"),
        "the real server gets the token"
    );
    assert!(
        attacker.accept().is_err(),
        "the redirect target must never be contacted"
    );
}

#[test]
fn oversized_response_bodies_are_rejected() {
    let big = "x".repeat(AUTH_MAX_BODY_BYTES as usize + 10);
    let body = format!(r#"{{"username":"{big}"}}"#);
    let (base, server) = one_shot_server(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    ));
    let http = AuthHttp::with_base(base, false);
    assert!(http.test_token("tok_tok_tok_tok_tok_tok").is_err());
    let _ = server.join();
}

#[test]
fn json_bodies_and_responses() {
    assert_eq!(
        login_request_body("bob", "p\"w\\", "ABC"),
        r#"{"username":"bob","password":"p\"w\\","guid":"ABC"}"#
    );
    let mut info = InfoString::new();
    info.set("name", "Bob").unwrap();
    info.set("password", "secret").unwrap();
    assert_eq!(
        challenge_request_body("c0ffee", &info),
        r#"{"challenge":"c0ffee","userinfo":"\\name\\Bob"}"#
    );
    let resp = r#"{ "token" : "tAk", "nested": {"x": 1}, "username":"Bob" }"#;
    assert_eq!(json_get_string(resp, "token").as_deref(), Some("tAk"));
    assert_eq!(json_get_string(resp, "username").as_deref(), Some("Bob"));
    assert_eq!(json_get_string(resp, "nested"), None);
    assert_eq!(
        json_get_string(r#"{"response":"r3sp"}"#, "response").as_deref(),
        Some("r3sp")
    );
}

#[test]
fn console_and_server_commands_follow_auth_c() {
    let mut state = AuthState {
        server: AUTH_DEFAULT_SERVER.to_owned(),
        ..AuthState::default()
    };
    let cmd = |s: &str| CmdArgs::tokenize(s);
    assert_eq!(
        state.console_command(&cmd("auth login bob")),
        AuthAction::Print("username and password are required".to_owned())
    );
    assert_eq!(
        state.console_command(&cmd("auth login bob hunter2")),
        AuthAction::Login {
            username: "bob".to_owned(),
            password: "hunter2".to_owned()
        }
    );
    assert_eq!(
        state.console_command(&cmd("auth logout")),
        AuthAction::Print("Not logged in".to_owned())
    );
    // Not logged in: server prompts are ignored.
    assert_eq!(state.server_command("auth-srv prompt"), AuthAction::None);

    state.set_login(Some("tok_tok_tok_tok_tok_tok"), "bob");
    assert!(state.is_active());
    assert_eq!(
        state.console_command(&cmd("auth login")),
        AuthAction::SendCommand("login bob".to_owned())
    );
    assert_eq!(
        state.console_command(&cmd("auth logout")),
        AuthAction::Logout
    );
    assert_eq!(
        state.server_command("auth-srv prompt"),
        AuthAction::SendCommand("login bob".to_owned())
    );
    assert_eq!(
        state.server_command("auth-srv challenge 5f3a"),
        AuthAction::FetchChallengeResponse("5f3a".to_owned())
    );
    assert_eq!(login_response_command("abc123"), "login-response abc123");
    assert_eq!(
        state.server_command("auth-srv verified 1"),
        AuthAction::Print("^5Logged in the server as bob".to_owned())
    );
    assert_eq!(
        state.server_command("auth-srv verified 0"),
        AuthAction::Print("^5Authentication failed as bob".to_owned())
    );
    assert_eq!(
        state.server_command("auth-srv challenge"),
        AuthAction::Print("Invalid server challenge message".to_owned())
    );

    let no_server = AuthState::default();
    assert_eq!(
        no_server.console_command(&cmd("auth login a b")),
        AuthAction::Print("Missing auth server".to_owned())
    );
}
