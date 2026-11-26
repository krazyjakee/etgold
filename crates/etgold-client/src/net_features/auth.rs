//! ET:Legacy central authentication on the live connection (#108).
//!
//! `auth login|logout` and `//auth-srv` handling run through [`etgold_net::AuthState`]; the
//! blocking HTTPS requests to `auth_server` run on worker threads and report back through
//! [`AuthClientState`]. The stored token (`fs_homepath/cl-token.dat`) is read once
//! `fs_homepath` is known and tested against the auth server (`Auth_TestToken`).
//!
//! At most [`MAX_AUTH_JOBS`] requests run at once and only one challenge per server connection
//! is in flight; challenge responses are tagged with the connection they were requested for and
//! dropped if the client has since moved to another server (or reconnected).

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarRegistry};
use etgold_net::{
    AuthAction, AuthHttp, AuthState, ConnectionState, clear_token, login_command,
    login_response_command, write_token,
};

use crate::bridge::ClientGameSession;
use crate::ui::{ConsoleState, CvarStore};

/// Most auth HTTP requests running at the same time.
pub const MAX_AUTH_JOBS: usize = 4;

/// The game-server connection a challenge was issued on: server address plus the handshake
/// challenge, which changes on every (re)connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionTag {
    addr: SocketAddr,
    challenge: i32,
}

/// Tag of the current connection, if any.
fn connection_tag(session: &ClientGameSession) -> Option<ConnectionTag> {
    let net = session.net.as_ref()?;
    Some(ConnectionTag {
        addr: net.server_addr()?,
        challenge: net.challenge(),
    })
}

/// Result of a worker-thread auth request. `Debug` redacts the token and challenge response.
#[derive(Clone, PartialEq, Eq)]
pub enum AuthResult {
    /// `Auth_ClientLoginCallback`: token and account name.
    LoggedIn {
        /// Token to store.
        token: String,
        /// Account name.
        username: String,
    },
    /// `Auth_ClientLoginTestCallback`: the stored token belongs to `username`.
    TokenValid(String),
    /// The stored token was rejected.
    TokenInvalid,
    /// `Auth_ClientChallengeCallback`: response (or error) for the server connection `tag`.
    ChallengeResponse {
        /// Connection the challenge came from.
        tag: ConnectionTag,
        /// The `login-response` value, or the failure.
        response: Result<String, String>,
    },
    /// A request failed.
    Failed(String),
}

impl fmt::Debug for AuthResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LoggedIn { username, .. } => f
                .debug_struct("LoggedIn")
                .field("token", &"<redacted>")
                .field("username", username)
                .finish(),
            Self::TokenValid(username) => f.debug_tuple("TokenValid").field(username).finish(),
            Self::TokenInvalid => f.write_str("TokenInvalid"),
            Self::ChallengeResponse { tag, response } => f
                .debug_struct("ChallengeResponse")
                .field("tag", tag)
                .field("ok", &response.is_ok())
                .finish(),
            Self::Failed(err) => f.debug_tuple("Failed").field(err).finish(),
        }
    }
}

/// Decrements the in-flight job count when a worker finishes (or panics).
struct JobGuard(Arc<AtomicUsize>);

impl Drop for JobGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Client auth state and the inbox of finished requests.
#[derive(Resource, Debug, Default)]
pub struct AuthClientState {
    /// Token / username / server.
    pub state: AuthState,
    /// `fs_homepath` the token was loaded from (`None` until known).
    home: Option<PathBuf>,
    inbox: Arc<Mutex<Vec<AuthResult>>>,
    /// Requests currently running on worker threads.
    in_flight: Arc<AtomicUsize>,
    /// Connection with a challenge request in flight (one at a time per connection).
    pending_challenge: Option<ConnectionTag>,
}

impl AuthClientState {
    /// Runs `job` on a worker thread unless [`MAX_AUTH_JOBS`] are already running or
    /// `auth_server` is not a valid `https://` URL.
    fn spawn(
        &self,
        job: impl FnOnce(AuthHttp) -> AuthResult + Send + 'static,
    ) -> Result<(), String> {
        if self.in_flight.load(Ordering::Acquire) >= MAX_AUTH_JOBS {
            return Err("auth: too many requests in progress".to_owned());
        }
        let http = AuthHttp::new(&self.state.server).map_err(|err| err.to_string())?;
        let inbox = Arc::clone(&self.inbox);
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        let guard = JobGuard(Arc::clone(&self.in_flight));
        std::thread::Builder::new()
            .name("etgold-auth".to_owned())
            .spawn(move || {
                let _guard = guard;
                let result = job(http);
                if let Ok(mut inbox) = inbox.lock() {
                    inbox.push(result);
                }
            })
            .map(drop)
            .map_err(|err| format!("auth: could not start request: {err}"))
    }

    fn take_results(&self) -> Vec<AuthResult> {
        self.inbox
            .lock()
            .map(|mut inbox| std::mem::take(&mut *inbox))
            .unwrap_or_default()
    }

    /// Forgets the logged-in account (`auth logout`, rejected token).
    fn clear_login(&mut self) {
        self.state.token.clear();
        self.state.username.clear();
        self.pending_challenge = None;
    }
}

fn home_path(cvars: &CvarRegistry) -> Option<PathBuf> {
    cvars
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// `Auth_SendToServer`: only while connected (`CA_CONNECTED..=CA_ACTIVE`).
fn send_to_server(session: &mut ClientGameSession, command: String) {
    if let Some(net) = session.net.as_mut()
        && net.state() >= ConnectionState::Connected
        && let Err(err) = net.queue_reliable_command(command)
    {
        warn!(%err, "failed to queue auth command");
    }
}

/// Starts a challenge request for connection `tag`, unless one is already in flight for it.
fn fetch_challenge_response(
    auth: &mut AuthClientState,
    tag: ConnectionTag,
    challenge: String,
    userinfo: etgold_cvar::InfoString,
) {
    if auth.pending_challenge == Some(tag) {
        debug!("auth: challenge already pending for this connection; ignoring");
        return;
    }
    let token = auth.state.token.clone();
    let spawned = auth.spawn(move |http| AuthResult::ChallengeResponse {
        tag,
        response: http
            .challenge_response(&token, &challenge, &userinfo)
            .map_err(|err| err.to_string()),
    });
    match spawned {
        Ok(()) => auth.pending_challenge = Some(tag),
        Err(err) => warn!(%err, "auth: challenge request not started"),
    }
}

/// Runs one [`AuthAction`]; returns console lines.
fn run_action(
    auth: &mut AuthClientState,
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    action: AuthAction,
) -> Vec<String> {
    match action {
        AuthAction::None => Vec::new(),
        AuthAction::Print(line) => vec![line],
        AuthAction::SendCommand(cmd) => {
            send_to_server(session, cmd);
            Vec::new()
        }
        AuthAction::Login { username, password } => {
            let guid = cvars.get_str("cl_guid").unwrap_or_default().to_owned();
            let spawned = auth.spawn(move |http| match http.login(&username, &password, &guid) {
                Ok((token, username)) => AuthResult::LoggedIn { token, username },
                Err(err) => AuthResult::Failed(err.to_string()),
            });
            spawned
                .err()
                .map(|err| format!("^1{err}"))
                .into_iter()
                .collect()
        }
        AuthAction::Logout => {
            auth.clear_login();
            if let Some(home) = &auth.home
                && let Err(err) = clear_token(home)
            {
                warn!(%err, "could not clear cl-token.dat");
            }
            send_to_server(session, etgold_net::auth::LOGOUT_COMMAND.to_owned());
            Vec::new()
        }
        AuthAction::FetchChallengeResponse(challenge) => {
            let Some(tag) = connection_tag(session) else {
                return Vec::new();
            };
            let userinfo = session
                .net
                .as_ref()
                .map(|n| n.config().userinfo.clone())
                .unwrap_or_else(|| cvars.userinfo_string());
            fetch_challenge_response(auth, tag, challenge, userinfo);
            Vec::new()
        }
    }
}

/// Applies one finished request. `current` is the connection now active; returns the console
/// line and the reliable command to send, if any.
fn apply_result(
    auth: &mut AuthClientState,
    current: Option<ConnectionTag>,
    result: AuthResult,
) -> (Option<String>, Option<String>) {
    match result {
        AuthResult::LoggedIn { token, username } => {
            auth.state.set_login(Some(&token), &username);
            if let Some(home) = &auth.home
                && let Err(err) = write_token(home, &token)
            {
                warn!(%err, "could not write cl-token.dat");
            }
            (
                Some(format!("Logged in as {}", auth.state.username)),
                Some(login_command(&auth.state.username)),
            )
        }
        AuthResult::TokenValid(username) => {
            if auth.state.token.is_empty() {
                // Logged out while the test was running.
                return (None, None);
            }
            auth.state.set_login(None, &username);
            (Some(format!("Logged in as {username}")), None)
        }
        AuthResult::TokenInvalid => {
            auth.clear_login();
            (Some("^1Could not log in with token".to_owned()), None)
        }
        AuthResult::ChallengeResponse { tag, response } => {
            if auth.pending_challenge == Some(tag) {
                auth.pending_challenge = None;
            }
            if current != Some(tag) || !auth.state.is_active() {
                debug!("auth: dropping challenge response for a previous connection");
                return (None, None);
            }
            match response {
                Ok(response) => (None, Some(login_response_command(&response))),
                Err(err) => (Some(format!("^1{err}")), None),
            }
        }
        AuthResult::Failed(err) => (Some(format!("^1{err}")), None),
    }
}

/// `Auth_Cmd_f`.
pub fn auth_command(
    auth: &mut AuthClientState,
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> Vec<String> {
    let action = auth.state.console_command(args);
    run_action(auth, session, cvars, action)
}

/// `Update`: token loading, finished requests, and `//auth-srv` commands.
pub fn auth_system(
    mut session: ResMut<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut console: ResMut<ConsoleState>,
    mut auth: ResMut<AuthClientState>,
) {
    // `Auth_Init`: read `cl-token.dat` once `fs_homepath` is known, then test the token.
    if auth.home.is_none()
        && let Some(home) = home_path(&cvars.0)
    {
        let server = cvars
            .0
            .get_str("auth_server")
            .unwrap_or(etgold_net::AUTH_DEFAULT_SERVER)
            .to_owned();
        auth.state = AuthState::load(&server, &home);
        auth.home = Some(home);
        if !auth.state.server.is_empty() && !auth.state.token.is_empty() {
            let token = auth.state.token.clone();
            let spawned = auth.spawn(move |http| match http.test_token(&token) {
                Ok(username) => AuthResult::TokenValid(username),
                Err(_) => AuthResult::TokenInvalid,
            });
            if let Err(err) = spawned {
                console.push_line(format!("^1{err}"));
            }
        }
    }

    let current = connection_tag(&session);
    for result in auth.take_results() {
        let (line, command) = apply_result(&mut auth, current, result);
        if let Some(command) = command {
            send_to_server(&mut session, command);
        }
        if let Some(line) = line {
            console.push_line(line);
        }
    }

    // `CL_GetServerCommand` → `Auth_Server_Command_f`.
    // Check read-only before mutably touching `session`, and avoid triggering
    // `ClientGameSession` change detection on frames with no pending auth commands.
    let commands = if session
        .net
        .as_ref()
        .is_some_and(|n| n.state() >= ConnectionState::Connected)
    {
        session
            .bypass_change_detection()
            .net
            .as_mut()
            .map(etgold_net::NetClient::take_auth_commands)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if !commands.is_empty() {
        session.set_changed();
    }
    for command in commands {
        let action = auth.state.server_command(&command);
        let auth = &mut *auth;
        for line in run_action(auth, &mut session, &cvars.0, action) {
            console.push_line(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logout_clears_token_and_needs_login() {
        let home = std::env::temp_dir().join(format!("etgold-client-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        write_token(&home, "0123456789abcdef0123456789abcdef").unwrap();

        let mut auth = AuthClientState {
            state: AuthState::load(etgold_net::AUTH_DEFAULT_SERVER, &home),
            home: Some(home.clone()),
            ..AuthClientState::default()
        };
        auth.state.set_login(None, "bob");
        let mut session = ClientGameSession::default();
        let cvars = CvarRegistry::new();
        let lines = auth_command(
            &mut auth,
            &mut session,
            &cvars,
            &CmdArgs::tokenize("auth logout"),
        );
        assert!(lines.is_empty());
        assert!(auth.state.token.is_empty());
        assert!(auth.state.username.is_empty(), "logout forgets the account");
        assert_eq!(etgold_net::read_token(&home), None);
        assert_eq!(
            auth_command(
                &mut auth,
                &mut session,
                &cvars,
                &CmdArgs::tokenize("auth logout")
            ),
            vec!["Not logged in".to_owned()]
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    fn tag(port: u16, challenge: i32) -> ConnectionTag {
        ConnectionTag {
            addr: SocketAddr::from(([127, 0, 0, 1], port)),
            challenge,
        }
    }

    fn logged_in() -> AuthClientState {
        let mut auth = AuthClientState {
            state: AuthState {
                server: etgold_net::AUTH_DEFAULT_SERVER.to_owned(),
                ..AuthState::default()
            },
            ..AuthClientState::default()
        };
        auth.state.set_login(Some("tok_tok_tok_tok_tok_tok"), "bob");
        auth
    }

    #[test]
    fn challenge_responses_only_reach_the_issuing_connection() {
        let mut auth = logged_in();
        let server_a = tag(27960, 11);
        auth.pending_challenge = Some(server_a);
        let result = || AuthResult::ChallengeResponse {
            tag: server_a,
            response: Ok("r3sp".to_owned()),
        };
        // Switched to server B (or reconnected to A with a new challenge): dropped.
        for current in [Some(tag(27961, 11)), Some(tag(27960, 12)), None] {
            auth.pending_challenge = Some(server_a);
            assert_eq!(apply_result(&mut auth, current, result()), (None, None));
            assert_eq!(auth.pending_challenge, None);
        }
        // Still on server A: answered.
        assert_eq!(
            apply_result(&mut auth, Some(server_a), result()),
            (None, Some("login-response r3sp".to_owned()))
        );
        // Logged out in the meantime: dropped.
        auth.clear_login();
        assert_eq!(
            apply_result(&mut auth, Some(server_a), result()),
            (None, None)
        );
    }

    #[test]
    fn token_invalid_clears_username_and_jobs_are_bounded() {
        let mut auth = logged_in();
        let (line, _) = apply_result(&mut auth, None, AuthResult::TokenInvalid);
        assert!(line.is_some());
        assert!(auth.state.token.is_empty() && auth.state.username.is_empty());

        let mut auth = logged_in();
        // Duplicate challenges for a connection with one in flight start nothing.
        let server = tag(27960, 7);
        auth.pending_challenge = Some(server);
        fetch_challenge_response(&mut auth, server, "c".to_owned(), Default::default());
        assert_eq!(auth.in_flight.load(Ordering::Acquire), 0);
        // At the job limit nothing is spawned either.
        auth.pending_challenge = None;
        auth.in_flight.store(MAX_AUTH_JOBS, Ordering::Release);
        fetch_challenge_response(&mut auth, server, "c".to_owned(), Default::default());
        assert_eq!(auth.pending_challenge, None);
        assert_eq!(auth.in_flight.load(Ordering::Acquire), MAX_AUTH_JOBS);
        assert!(auth.spawn(|_| AuthResult::TokenInvalid).is_err());
        // A non-https auth_server never gets a request.
        auth.in_flight.store(0, Ordering::Release);
        auth.state.server = "http://plain.example".to_owned();
        assert!(auth.spawn(|_| AuthResult::TokenInvalid).is_err());
        assert_eq!(auth.in_flight.load(Ordering::Acquire), 0);
    }

    #[test]
    fn results_do_not_leak_secrets_in_debug() {
        let text = format!(
            "{:?}",
            AuthResult::LoggedIn {
                token: "secret_token_value".to_owned(),
                username: "bob".to_owned(),
            }
        );
        assert!(!text.contains("secret_token_value"), "{text}");
    }
}
