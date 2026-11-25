//! ET:Legacy central authentication on the live connection (#108).
//!
//! `auth login|logout` and `//auth-srv` handling run through [`etgold_net::AuthState`]; the
//! blocking HTTPS requests to `auth_server` run on worker threads and report back through
//! [`AuthClientState`]. The stored token (`fs_homepath/cl-token.dat`) is read once
//! `fs_homepath` is known and tested against the auth server (`Auth_TestToken`).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarRegistry};
use etgold_net::{
    AuthAction, AuthHttp, AuthState, ConnectionState, clear_token, login_command,
    login_response_command, write_token,
};

use crate::bridge::ClientGameSession;
use crate::ui::{ConsoleState, CvarStore};

/// Result of a worker-thread auth request.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// `Auth_ClientChallengeCallback`: response for the server.
    ChallengeResponse(String),
    /// A request failed.
    Failed(String),
}

/// Client auth state and the inbox of finished requests.
#[derive(Resource, Debug, Default)]
pub struct AuthClientState {
    /// Token / username / server.
    pub state: AuthState,
    /// `fs_homepath` the token was loaded from (`None` until known).
    home: Option<PathBuf>,
    inbox: Arc<Mutex<Vec<AuthResult>>>,
}

impl AuthClientState {
    fn spawn(&self, job: impl FnOnce(AuthHttp) -> AuthResult + Send + 'static) {
        let http = AuthHttp::new(&self.state.server);
        let inbox = Arc::clone(&self.inbox);
        std::thread::spawn(move || {
            let result = job(http);
            if let Ok(mut inbox) = inbox.lock() {
                inbox.push(result);
            }
        });
    }

    fn take_results(&self) -> Vec<AuthResult> {
        self.inbox
            .lock()
            .map(|mut inbox| std::mem::take(&mut *inbox))
            .unwrap_or_default()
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
            auth.spawn(move |http| match http.login(&username, &password, &guid) {
                Ok((token, username)) => AuthResult::LoggedIn { token, username },
                Err(err) => AuthResult::Failed(err.to_string()),
            });
            Vec::new()
        }
        AuthAction::Logout => {
            auth.state.token.clear();
            if let Some(home) = &auth.home
                && let Err(err) = clear_token(home)
            {
                warn!(%err, "could not clear cl-token.dat");
            }
            send_to_server(session, etgold_net::auth::LOGOUT_COMMAND.to_owned());
            Vec::new()
        }
        AuthAction::FetchChallengeResponse(challenge) => {
            let token = auth.state.token.clone();
            let userinfo = session
                .net
                .as_ref()
                .map(|n| n.config().userinfo.clone())
                .unwrap_or_else(|| cvars.userinfo_string());
            auth.spawn(
                move |http| match http.challenge_response(&token, &challenge, &userinfo) {
                    Ok(response) => AuthResult::ChallengeResponse(response),
                    Err(err) => AuthResult::Failed(err.to_string()),
                },
            );
            Vec::new()
        }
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
            auth.spawn(move |http| match http.test_token(&token) {
                Ok(username) => AuthResult::TokenValid(username),
                Err(_) => AuthResult::TokenInvalid,
            });
        }
    }

    for result in auth.take_results() {
        let line = match result {
            AuthResult::LoggedIn { token, username } => {
                auth.state.set_login(Some(&token), &username);
                if let Some(home) = &auth.home
                    && let Err(err) = write_token(home, &token)
                {
                    warn!(%err, "could not write cl-token.dat");
                }
                send_to_server(&mut session, login_command(&auth.state.username));
                Some(format!("Logged in as {}", auth.state.username))
            }
            AuthResult::TokenValid(username) => {
                auth.state.set_login(None, &username);
                Some(format!("Logged in as {username}"))
            }
            AuthResult::TokenInvalid => {
                auth.state.token.clear();
                Some("^1Could not log in with token".to_owned())
            }
            AuthResult::ChallengeResponse(response) => {
                send_to_server(&mut session, login_response_command(&response));
                None
            }
            AuthResult::Failed(err) => Some(format!("^1{err}")),
        };
        if let Some(line) = line {
            console.push_line(line);
        }
    }

    // `CL_GetServerCommand` → `Auth_Server_Command_f`.
    let commands = session
        .net
        .as_mut()
        .map(etgold_net::NetClient::take_auth_commands)
        .unwrap_or_default();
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
}
