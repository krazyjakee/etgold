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
//! The HTTP calls are blocking; run [`AuthHttp`] requests off the frame thread. They only go to
//! `https://` servers, never follow redirects (the `X-ETL-KEY` token would be forwarded) and cap
//! response bodies at [`AUTH_MAX_BODY_BYTES`]. Secrets are written owner-only (`0600`).

use std::fmt;
use std::io::Read;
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
/// Largest auth server response body read.
pub const AUTH_MAX_BODY_BYTES: u64 = 64 * 1024;
/// Largest token file read (a token plus padding / line ending).
const AUTH_TOKEN_FILE_MAX: u64 = 256;
/// Deepest JSON nesting [`json_get_string`] walks through.
const JSON_MAX_DEPTH: usize = 32;

/// `<home>/cl-token.dat`.
#[must_use]
pub fn token_path(home_path: &Path) -> PathBuf {
    home_path.join(AUTH_TOKEN_FILE)
}

/// Whether `token` is a usable auth token: [`AUTH_TOKEN_MIN_LEN`]..[`AUTH_TOKEN_SIZE`] printable
/// ASCII characters (no spaces or control characters, so it is safe in an HTTP header).
#[must_use]
pub fn is_valid_token(token: &str) -> bool {
    (AUTH_TOKEN_MIN_LEN..AUTH_TOKEN_SIZE).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_graphic())
}

/// `Auth_ReadToken`: the stored token, or `None` when missing, cleared or invalid. Trailing NUL
/// padding and line endings are trimmed before the length check.
#[must_use]
pub fn read_token(home_path: &Path) -> Option<String> {
    let file = std::fs::File::open(token_path(home_path)).ok()?;
    let mut bytes = Vec::new();
    file.take(AUTH_TOKEN_FILE_MAX + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > AUTH_TOKEN_FILE_MAX {
        return None;
    }
    let token = String::from_utf8(bytes).ok()?;
    let token = token.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    is_valid_token(token).then(|| token.to_owned())
}

/// `Auth_WriteTokenToFile` (atomic, owner-only). Invalid tokens are refused.
pub fn write_token(home_path: &Path, token: &str) -> Result<(), NetError> {
    if token.is_empty() {
        return Ok(());
    }
    if !is_valid_token(token) {
        return Err(NetError::Command(
            "auth: refusing to store an invalid token".to_owned(),
        ));
    }
    crate::etkey::write_private_file(&token_path(home_path), token.as_bytes())?;
    Ok(())
}

/// `Auth_ClearToken`: overwrites the token file with `NOP`.
pub fn clear_token(home_path: &Path) -> Result<(), NetError> {
    crate::etkey::write_private_file(&token_path(home_path), AUTH_CLEARED_TOKEN.as_bytes())?;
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

/// Strips characters that could break out of a single reliable-command argument (control
/// characters, whitespace, `"` and `;`).
#[must_use]
pub fn sanitize_command_arg(arg: &str) -> String {
    arg.chars()
        .filter(|c| !c.is_control() && !c.is_whitespace() && !matches!(c, '"' | ';'))
        .collect()
}

/// `login <username>` reliable command.
#[must_use]
pub fn login_command(username: &str) -> String {
    let username = sanitize_command_arg(username);
    format!("login {}", truncate(&username, AUTH_USERNAME_SIZE - 1))
}

/// `login-response <response>` reliable command answering a server challenge.
#[must_use]
pub fn login_response_command(response: &str) -> String {
    format!("login-response {}", sanitize_command_arg(response))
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

/// Byte cursor over a JSON document.
struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl JsonCursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    /// Skips whitespace and consumes `b` if it is next.
    fn eat(&mut self, b: u8) -> bool {
        self.skip_ws();
        if self.peek() == Some(b) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.bytes.get(self.pos..self.pos + 4)?;
        if !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        self.pos += 4;
        u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    }

    /// The code point of a `\uXXXX` escape (after the `\u`), combining UTF-16 surrogate pairs.
    /// Unpaired surrogates decode to U+FFFD.
    fn unicode_escape(&mut self) -> Option<char> {
        let first = self.hex4()?;
        let code = match first {
            0xD800..=0xDBFF => {
                if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u".as_slice()) {
                    let resume = self.pos;
                    self.pos += 2;
                    match self.hex4()? {
                        low @ 0xDC00..=0xDFFF => {
                            0x1_0000 + ((first - 0xD800) << 10) + (low - 0xDC00)
                        }
                        _ => {
                            // Not a low surrogate: decode it as its own escape.
                            self.pos = resume;
                            0xFFFD
                        }
                    }
                } else {
                    0xFFFD
                }
            }
            0xDC00..=0xDFFF => 0xFFFD,
            code => code,
        };
        Some(char::from_u32(code).unwrap_or('\u{fffd}'))
    }

    /// Parses a string literal (after optional whitespace).
    fn string(&mut self) -> Option<String> {
        self.skip_ws();
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            let b = self.peek()?;
            self.pos += 1;
            match b {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let esc = self.peek()?;
                    self.pos += 1;
                    let c = match esc {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => self.unicode_escape()?,
                        _ => return None,
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
                0x00..=0x1f => return None,
                b => out.push(b),
            }
        }
    }

    /// Skips any value (string, object, array, number or literal), honouring nesting.
    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > JSON_MAX_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'"' => self.string().map(|_| ()),
            b'{' => {
                self.pos += 1;
                if self.eat(b'}') {
                    return Some(());
                }
                loop {
                    self.string()?;
                    if !self.eat(b':') {
                        return None;
                    }
                    self.skip_value(depth + 1)?;
                    if !self.eat(b',') {
                        return self.eat(b'}').then_some(());
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                if self.eat(b']') {
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    if !self.eat(b',') {
                        return self.eat(b']').then_some(());
                    }
                }
            }
            _ => {
                // Number, `true`, `false` or `null`.
                let start = self.pos;
                while self
                    .peek()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
                {
                    self.pos += 1;
                }
                (self.pos > start).then_some(())
            }
        }
    }
}

/// The string value of top-level member `key` in a JSON object (`cJSON_GetObjectItem` +
/// `cJSON_GetStringValue`); `None` when absent, not a string or the document is malformed.
/// Members of nested objects never match.
#[must_use]
pub fn json_get_string(json: &str, key: &str) -> Option<String> {
    let mut cur = JsonCursor {
        bytes: json.as_bytes(),
        pos: 0,
    };
    if !cur.eat(b'{') || cur.eat(b'}') {
        return None;
    }
    loop {
        let name = cur.string()?;
        if !cur.eat(b':') {
            return None;
        }
        cur.skip_ws();
        if name == key {
            return if cur.peek() == Some(b'"') {
                cur.string()
            } else {
                None
            };
        }
        cur.skip_value(1)?;
        if !cur.eat(b',') {
            return None;
        }
    }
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

/// Placeholder printed instead of secrets by the `Debug` impls.
const REDACTED: &str = "<redacted>";

/// Work the client must do in reaction to an `auth` console command or `//auth-srv` command.
///
/// `Debug` redacts the password.
#[derive(Clone, PartialEq, Eq)]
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

impl fmt::Debug for AuthAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Print(line) => f.debug_tuple("Print").field(line).finish(),
            Self::SendCommand(cmd) => f.debug_tuple("SendCommand").field(cmd).finish(),
            Self::Login { username, .. } => f
                .debug_struct("Login")
                .field("username", username)
                .field("password", &REDACTED)
                .finish(),
            Self::Logout => f.write_str("Logout"),
            Self::FetchChallengeResponse(challenge) => f
                .debug_tuple("FetchChallengeResponse")
                .field(challenge)
                .finish(),
        }
    }
}

/// Client auth state (`authData` + `auth_server`). `Debug` redacts the token.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AuthState {
    /// Auth server base URL (`auth_server`); empty disables authentication.
    pub server: String,
    /// Stored token (`authData.authToken`).
    pub token: String,
    /// Logged-in account (`authData.username`), known after a login or token test.
    pub username: String,
}

impl fmt::Debug for AuthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthState")
            .field("server", &self.server)
            .field("token", &if self.token.is_empty() { "" } else { REDACTED })
            .field("username", &self.username)
            .finish()
    }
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
        // `is_active` already guarantees a token and username, so (unlike `auth.c`'s unreachable
        // "Need to send ..." branches) prompts and challenges are always answered here.
        if sub.eq_ignore_ascii_case("prompt") {
            AuthAction::SendCommand(login_command(&self.username))
        } else if sub.eq_ignore_ascii_case("challenge") {
            if args.argc() == 3 {
                AuthAction::FetchChallengeResponse(args.argv(2).to_owned())
            } else {
                AuthAction::Print("Invalid server challenge message".to_owned())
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

/// Validates an `auth_server` base URL: `https://host[:port][/path]` without credentials,
/// query, fragment, whitespace or control characters. Returns it without trailing `/`.
pub fn validate_auth_server(server: &str) -> Result<String, NetError> {
    let invalid = |why: &str| NetError::Command(format!("auth_server {server:?} rejected: {why}"));
    let server = server.trim().trim_end_matches('/');
    let rest = server
        .get(..8)
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .map(|_| &server[8..])
        .ok_or_else(|| invalid("only https:// is allowed"))?;
    if rest
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '\\'))
    {
        return Err(invalid("invalid characters"));
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.contains('@') {
        return Err(invalid("credentials in the URL are not allowed"));
    }
    let port = if let Some(v6) = authority.strip_prefix('[') {
        let (host, after) = v6.split_once(']').ok_or_else(|| invalid("bad IPv6 host"))?;
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(invalid("bad IPv6 host"));
        }
        match after {
            "" => None,
            _ => Some(after.strip_prefix(':').ok_or_else(|| invalid("bad port"))?),
        }
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        {
            return Err(invalid("bad host"));
        }
        port
    };
    if let Some(port) = port
        && !port.parse::<u16>().is_ok_and(|p| p != 0)
    {
        return Err(invalid("bad port"));
    }
    Ok(if path.is_empty() {
        format!("https://{authority}")
    } else {
        format!("https://{authority}/{path}")
    })
}

/// Blocking HTTPS client for the auth server.
#[derive(Debug, Clone)]
pub struct AuthHttp {
    server: String,
    agent: ureq::Agent,
}

impl AuthHttp {
    /// Client for the `auth_server` base URL; fails unless it is a valid `https://` URL
    /// ([`validate_auth_server`]).
    pub fn new(server: &str) -> Result<Self, NetError> {
        Ok(Self::with_base(validate_auth_server(server)?, true))
    }

    fn with_base(server: String, https_only: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(AUTH_HTTP_TIMEOUT))
            .user_agent(crate::systeminfo::ET_VERSION)
            .https_only(https_only)
            // Never follow redirects: the `X-ETL-KEY` header would be forwarded verbatim,
            // even cross-origin or to plain http.
            .max_redirects(0)
            .build();
        Self {
            server,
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
        read_body(req.send(body).map_err(http_error)?)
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
            (Some(token), Some(user)) if is_valid_token(&token) => Ok((token, user)),
            _ => Err(NetError::Command("auth: login rejected".to_owned())),
        }
    }

    /// `Auth_TestToken`: the account name the stored token belongs to.
    pub fn test_token(&self, token: &str) -> Result<String, NetError> {
        let resp = self
            .agent
            .get(self.url(AUTH_CLIENT_LOGIN))
            .header(AUTH_TOKEN_HEADER, token)
            .call()
            .map_err(http_error)?;
        let body = read_body(resp)?;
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

/// Rejects non-2xx responses (redirects included) and reads at most [`AUTH_MAX_BODY_BYTES`].
fn read_body(mut resp: ureq::http::Response<ureq::Body>) -> Result<String, NetError> {
    let status = resp.status();
    if status.is_redirection() {
        return Err(NetError::Command(format!(
            "auth server redirect refused (HTTP {})",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        return Err(NetError::Command(format!(
            "auth server returned HTTP {}",
            status.as_u16()
        )));
    }
    resp.body_mut()
        .with_config()
        .limit(AUTH_MAX_BODY_BYTES)
        .read_to_string()
        .map_err(http_error)
}

fn http_error(err: ureq::Error) -> NetError {
    NetError::Command(format!("auth server request failed: {err}"))
}

#[cfg(test)]
mod tests;
