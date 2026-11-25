//! ET:Legacy central authentication, client side (`src/qcommon/auth.c` with `LEGACY_AUTH`,
//! `//auth-srv` handling in `src/client/cl_cgame.c`, `etlegacy/etlegacy@9a1318e`).
//!
//! - `auth login <user> <password>` posts the credentials and `cl_guid` to the auth server,
//!   stores the returned token in `<fs_homepath>/cl-token.dat` and sends `login <user>` to the
//!   game server. With a stored token only `login <user>` is sent.
//! - `auth logout` overwrites the token file with `NOP` and sends `logout`.
//! - The game server drives the handshake with `//auth-srv prompt | challenge <c> |
//!   verified <0|1> | logout <name>` comment commands; a challenge is answered by asking the
//!   auth server for a response (`login-response <r>`).
//! - Servers also send a user-facing `authMsg "<text>"` cgame command (handled by the cgame).
//!
//! The HTTP calls are blocking; run [`AuthHttp`] requests off the frame thread.

use std::path::{Path, PathBuf};
use std::time::Duration;

use etgold_cvar::{CmdArgs, InfoString};

use crate::error::NetError;

/// Token file in `fs_homepath` (`AUTH_TOKEN_FILE`).
pub const AUTH_TOKEN_FILE: &str = "cl-token.dat";
/// `AUTH_TOKEN_SIZE` (64 characters + NUL).
pub const AUTH_TOKEN_SIZE: usize = 65;
/// `AUTH_USERNAME_SIZE` (64 characters + NUL).
pub const AUTH_USERNAME_SIZE: usize = 65;
/// Shortest token file accepted by `Auth_ReadToken`.
pub const AUTH_TOKEN_MIN_LEN: usize = 20;
/// Default `auth_server` (`AUTH_DEFAULT_SERVER`).
pub const AUTH_DEFAULT_SERVER: &str = "https://master.etlegacy.com";
/// `AUTH_CLIENT_LOGIN`: `POST` credentials, or `GET` with a token to test it.
pub const AUTH_CLIENT_LOGIN: &str = "/api/client/login";
/// `AUTH_CLIENT_CHALLENGE`: `POST` a server challenge for a response.
pub const AUTH_CLIENT_CHALLENGE: &str = "/api/client/auth/challenge";
/// Header carrying the token (`X-ETL-KEY`).
pub const AUTH_TOKEN_HEADER: &str = "X-ETL-KEY";
/// Cleared token file contents (`Auth_ClearToken`).
pub const AUTH_CLEARED_TOKEN: &str = "NOP";
/// HTTP timeout for auth requests.
pub const AUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// `<home>/cl-token.dat`.
#[must_use]
pub fn token_path(home_path: &Path) -> PathBuf {
    home_path.join(AUTH_TOKEN_FILE)
}

/// `Auth_ReadToken`: the stored token, or `None` when missing, cleared or of invalid length.
#[must_use]
pub fn read_token(home_path: &Path) -> Option<String> {
    let bytes = std::fs::read(token_path(home_path)).ok()?;
    if bytes.len() >= AUTH_TOKEN_SIZE || bytes.len() < AUTH_TOKEN_MIN_LEN {
        return None;
    }
    let token = String::from_utf8(bytes).ok()?;
    let token = token.trim_end_matches('\0').to_owned();
    (!token.is_empty()).then_some(token)
}

/// `Auth_WriteTokenToFile`.
pub fn write_token(home_path: &Path, token: &str) -> Result<(), NetError> {
    if token.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(home_path)?;
    std::fs::write(token_path(home_path), truncate(token, AUTH_TOKEN_SIZE - 1))?;
    Ok(())
}

/// `Auth_ClearToken`: overwrites the token file with `NOP`.
pub fn clear_token(home_path: &Path) -> Result<(), NetError> {
    std::fs::create_dir_all(home_path)?;
    std::fs::write(token_path(home_path), AUTH_CLEARED_TOKEN)?;
    Ok(())
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `login <username>` reliable command.
#[must_use]
pub fn login_command(username: &str) -> String {
    format!("login {username}")
}

/// `login-response <response>` reliable command answering a server challenge.
#[must_use]
pub fn login_response_command(response: &str) -> String {
    format!("login-response {response}")
}

/// `logout` reliable command.
pub const LOGOUT_COMMAND: &str = "logout";

/// Escapes `s` as a JSON string literal (`cJSON_PrintUnformatted`).
#[must_use]
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Builds a flat JSON object of string members.
#[must_use]
pub fn json_object(members: &[(&str, &str)]) -> String {
    let body: Vec<String> = members
        .iter()
        .map(|(k, v)| format!("{}:{}", json_string(k), json_string(v)))
        .collect();
    format!("{{{}}}", body.join(","))
}

/// Parses a JSON string literal starting at `chars[*i] == '"'`, advancing past it.
fn parse_json_string(chars: &[char], i: &mut usize) -> Option<String> {
    if chars.get(*i) != Some(&'"') {
        return None;
    }
    *i += 1;
    let mut out = String::new();
    while let Some(&c) = chars.get(*i) {
        *i += 1;
        match c {
            '"' => return Some(out),
            '\\' => {
                let esc = *chars.get(*i)?;
                *i += 1;
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' => {
                        let hex: String = chars.get(*i..*i + 4)?.iter().collect();
                        *i += 4;
                        let code = u32::from_str_radix(&hex, 16).ok()?;
                        out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                    }
                    other => out.push(other),
                }
            }
            c => out.push(c),
        }
    }
    None
}

/// The string value of member `key` in a JSON object (`cJSON_GetStringValue`); `None` when
/// absent or not a string.
#[must_use]
pub fn json_get_string(json: &str, key: &str) -> Option<String> {
    let chars: Vec<char> = json.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '"' {
            let name = parse_json_string(&chars, &mut i)?;
            let mut j = i;
            while chars.get(j).is_some_and(|c| c.is_whitespace()) {
                j += 1;
            }
            if chars.get(j) == Some(&':') {
                j += 1;
                while chars.get(j).is_some_and(|c| c.is_whitespace()) {
                    j += 1;
                }
                if name == key {
                    return parse_json_string(&chars, &mut j);
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

/// `Auth_ClientLogin` body: `{"username","password","guid"}`.
#[must_use]
pub fn login_request_body(username: &str, password: &str, guid: &str) -> String {
    json_object(&[
        ("username", username),
        ("password", password),
        ("guid", guid),
    ])
}

/// `Auth_Client_FetchResponse` body: `{"challenge","userinfo"}` with `password` removed from
/// the userinfo.
#[must_use]
pub fn challenge_request_body(challenge: &str, userinfo: &InfoString) -> String {
    let mut info = userinfo.clone();
    info.remove("password");
    json_object(&[
        ("challenge", challenge),
        ("userinfo", &info.to_wire_string()),
    ])
}

/// Work the client must do in reaction to an `auth` console command or `//auth-srv` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthAction {
    /// Nothing to do.
    None,
    /// Print a console line.
    Print(String),
    /// Queue a reliable command for the game server.
    SendCommand(String),
    /// `POST` credentials to the auth server (`Auth_ClientLogin`).
    Login {
        /// Account name.
        username: String,
        /// Account password.
        password: String,
    },
    /// Clear the stored token and send `logout` (`auth logout`).
    Logout,
    /// Ask the auth server to answer a server challenge (`Auth_Client_FetchResponse`).
    FetchChallengeResponse(String),
}

/// Client auth state (`authData` + `auth_server`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthState {
    /// Auth server base URL (`auth_server`); empty disables authentication.
    pub server: String,
    /// Stored token (`authData.authToken`).
    pub token: String,
    /// Logged-in account (`authData.username`), known after a login or token test.
    pub username: String,
}

impl AuthState {
    /// State for `server`, loading the token from `home_path` (`Auth_Init` / `Auth_ReadToken`).
    #[must_use]
    pub fn load(server: &str, home_path: &Path) -> Self {
        Self {
            server: server.to_owned(),
            token: read_token(home_path).unwrap_or_default(),
            username: String::new(),
        }
    }

    /// `Auth_Active`: token, username and auth server all present.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.token.is_empty() && !self.username.is_empty() && !self.server.is_empty()
    }

    /// Records a successful login / token test.
    pub fn set_login(&mut self, token: Option<&str>, username: &str) {
        if let Some(token) = token {
            truncate(token, AUTH_TOKEN_SIZE - 1).clone_into(&mut self.token);
        }
        truncate(username, AUTH_USERNAME_SIZE - 1).clone_into(&mut self.username);
    }

    /// `Auth_Cmd_f`: `auth login [<user> <password>]` / `auth logout`.
    #[must_use]
    pub fn console_command(&self, args: &CmdArgs) -> AuthAction {
        if self.server.is_empty() {
            return AuthAction::Print("Missing auth server".to_owned());
        }
        if args.argc() < 2 {
            return AuthAction::Print("Requires arguments".to_owned());
        }
        let sub = args.argv(1);
        if sub.eq_ignore_ascii_case("login") {
            if !self.token.is_empty() && !self.username.is_empty() {
                return AuthAction::SendCommand(login_command(&self.username));
            }
            if args.argc() < 4 {
                return AuthAction::Print("username and password are required".to_owned());
            }
            return AuthAction::Login {
                username: args.argv(2).to_owned(),
                password: args.argv(3).to_owned(),
            };
        }
        if !self.is_active() {
            return AuthAction::Print("Not logged in".to_owned());
        }
        if sub.eq_ignore_ascii_case("logout") {
            AuthAction::Logout
        } else {
            AuthAction::Print(format!("Unknown command: {sub}"))
        }
    }

    /// `Auth_Server_Command_f`: reacts to `auth-srv ...` (the text after `//`).
    #[must_use]
    pub fn server_command(&self, command: &str) -> AuthAction {
        if !self.is_active() {
            return AuthAction::None;
        }
        let args = CmdArgs::tokenize(command);
        if args.argc() < 2 {
            return AuthAction::Print("Server auth missing arguments".to_owned());
        }
        let sub = args.argv(1);
        let have_login = !self.token.is_empty() && !self.username.is_empty();
        if sub.eq_ignore_ascii_case("prompt") {
            if have_login {
                AuthAction::SendCommand(login_command(&self.username))
            } else {
                AuthAction::Print("Need to send login info to the server".to_owned())
            }
        } else if sub.eq_ignore_ascii_case("challenge") {
            if args.argc() != 3 {
                AuthAction::Print("Invalid server challenge message".to_owned())
            } else if have_login {
                AuthAction::FetchChallengeResponse(args.argv(2).to_owned())
            } else {
                AuthAction::Print("Need to send challenge response to the server".to_owned())
            }
        } else if sub.eq_ignore_ascii_case("verified") {
            if args.argc() != 3 {
                return AuthAction::Print("Invalid server verified message".to_owned());
            }
            let ok = args.argv(2).trim().parse::<i32>().unwrap_or(0) == 1;
            AuthAction::Print(if ok {
                format!("^5Logged in the server as {}", self.username)
            } else {
                format!("^5Authentication failed as {}", self.username)
            })
        } else if sub.eq_ignore_ascii_case("logout") {
            if args.argc() != 3 {
                return AuthAction::Print("Invalid server logout message".to_owned());
            }
            AuthAction::Print(format!("^5Logged out of the server as {}", args.argv(2)))
        } else {
            AuthAction::None
        }
    }
}

/// Blocking HTTPS client for the auth server.
#[derive(Debug, Clone)]
pub struct AuthHttp {
    server: String,
    agent: ureq::Agent,
}

impl AuthHttp {
    /// Client for the `auth_server` base URL.
    #[must_use]
    pub fn new(server: &str) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(AUTH_HTTP_TIMEOUT))
            .user_agent(crate::systeminfo::ET_VERSION)
            .build();
        Self {
            server: server.trim_end_matches('/').to_owned(),
            agent: ureq::Agent::new_with_config(config),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.server)
    }

    fn post(&self, path: &str, token: Option<&str>, body: &str) -> Result<String, NetError> {
        let mut req = self
            .agent
            .post(self.url(path))
            .header("Content-Type", "application/json");
        if let Some(token) = token.filter(|t| !t.is_empty()) {
            req = req.header(AUTH_TOKEN_HEADER, token);
        }
        let mut resp = req.send(body).map_err(http_error)?;
        resp.body_mut().read_to_string().map_err(http_error)
    }

    /// `Auth_ClientLogin`: returns `(token, username)`.
    pub fn login(
        &self,
        username: &str,
        password: &str,
        guid: &str,
    ) -> Result<(String, String), NetError> {
        let body = self.post(
            AUTH_CLIENT_LOGIN,
            None,
            &login_request_body(username, password, guid),
        )?;
        match (
            json_get_string(&body, "token"),
            json_get_string(&body, "username"),
        ) {
            (Some(token), Some(user)) => Ok((token, user)),
            _ => Err(NetError::Command("auth: login rejected".to_owned())),
        }
    }

    /// `Auth_TestToken`: the account name the stored token belongs to.
    pub fn test_token(&self, token: &str) -> Result<String, NetError> {
        let mut resp = self
            .agent
            .get(self.url(AUTH_CLIENT_LOGIN))
            .header(AUTH_TOKEN_HEADER, token)
            .call()
            .map_err(http_error)?;
        let body = resp.body_mut().read_to_string().map_err(http_error)?;
        json_get_string(&body, "username")
            .ok_or_else(|| NetError::Command("Could not log in with token".to_owned()))
    }

    /// `Auth_Client_FetchResponse`: the `login-response` value for a server challenge.
    pub fn challenge_response(
        &self,
        token: &str,
        challenge: &str,
        userinfo: &InfoString,
    ) -> Result<String, NetError> {
        let body = self.post(
            AUTH_CLIENT_CHALLENGE,
            Some(token),
            &challenge_request_body(challenge, userinfo),
        )?;
        json_get_string(&body, "response")
            .ok_or_else(|| NetError::Command("auth: no challenge response".to_owned()))
    }
}

fn http_error(err: ureq::Error) -> NetError {
    NetError::Command(format!("auth server request failed: {err}"))
}

#[cfg(test)]
mod tests {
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
}
