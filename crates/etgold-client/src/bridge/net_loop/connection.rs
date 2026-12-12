//! Connection console commands (`connect`, `reconnect`, `disconnect`, `rcon`, `serverstatus`, `ping`) and their state resets (`CL_Connect_f`, `CL_Disconnect`).

use std::net::SocketAddr;

use bevy::prelude::*;
use etgold_cgame::{CGameModule, CGameRuntime};
use etgold_cvar::{CmdArgs, CvarRegistry};
// The `CL_CreateNewCommands` / `CL_ReadyToSendPacket` pacing lives in `etgold_net::pacing`
// so the live `etlded` harness drives the exact same connect path.
use etgold_net::{AddressFamily, NetClient, NetClientConfig, ServerTarget};

use super::{LinkPhase, LinkState};
use crate::bridge::ClientGameSession;
use crate::bridge::cgame_cmds::UI_SERVER_COMMANDS;
use crate::ui::console::ConsolePrintEvent;

/// Splits `[-4|-6] <target>` console arguments.
pub(super) fn family_and_target(args: &CmdArgs) -> (AddressFamily, Option<String>) {
    let first = args.argv(1);
    let (family, target) = match AddressFamily::from_flag(first) {
        Some(family) => (family, args.argv(2)),
        None => (AddressFamily::Any, first),
    };
    let target = (!target.is_empty()).then(|| target.to_owned());
    (family, target)
}

/// Returns the session's [`NetClient`], creating an idle one from cvars if needed (`ping`,
/// `serverstatus` and `rcon` work without a connection).
pub fn ensure_client<'a>(
    session: &'a mut ClientGameSession,
    cvars: &CvarRegistry,
) -> Result<&'a mut NetClient, String> {
    if session.net.is_none() {
        let mut config = NetClientConfig::from_cvars(cvars);
        // The bridge sends `cp` itself once the map is loaded (loading state).
        config.auto_send_cp = false;
        // A new connection never carries a previous server's mod GUID: the server's mod is
        // unknown until its gamestate, after which `sync_mod_guid_userinfo_system` adds the one
        // GUID that mod reads.
        for name in etgold_net::MOD_GUID_CVARS {
            let _ = config.userinfo.remove(name);
        }
        session.net = Some(NetClient::bind_ephemeral(config).map_err(|e| e.to_string())?);
    }
    session
        .net
        .as_mut()
        .ok_or_else(|| "network client unavailable".to_owned())
}

/// Logs what the server sent that this client could not map, and how well prediction held,
/// since the last time it was logged ([`etgold_cgame::CompatLog`]). Every level a player
/// leaves therefore puts its compat report in the log without anyone running `compat_report`.
fn log_compat_report(cgame: &mut CGameRuntime) {
    if !cgame.compat.has_unreported() {
        return;
    }
    cgame.compat.mark_reported();
    for line in cgame.compat_report(UI_SERVER_COMMANDS).lines() {
        tracing::info!("compat: {line}");
    }
}

/// Drops all level state: cgame, link phase, pending output.
pub(super) fn reset_game(session: &mut ClientGameSession) {
    if session.link.hosted {
        // Discard the ephemeral endpoint and join password with the hosted session.
        session.net = None;
    }
    log_compat_report(&mut session.cgame);
    session.cgame.shutdown();
    session.link = LinkState::default();
}

/// `connect [-4|-6] <server>`.
pub fn connect(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
    now_secs: f64,
) -> Result<SocketAddr, String> {
    let (family, Some(target)) = family_and_target(args) else {
        return Err("usage: connect [-4|-6] <server>".to_owned());
    };
    // Frees our slot on the previous server: `disconnect` is sent `DISCONNECT_PACKET_COUNT`
    // times before the client and its socket are dropped (#234).
    disconnect(session);
    // The compat log describes one connection; the previous server's ends here.
    session.cgame.reset_compat_log();
    // Fresh client so changed userinfo / qport / cvars are picked up.
    session.net = None;
    let addr = ensure_client(session, cvars)?
        .connect_to(&target, family)
        .map_err(|e| e.to_string())?;
    session.link = LinkState::enter(LinkPhase::Handshake, now_secs);
    session.link.pending_password = ServerTarget::parse(&target).ok().and_then(|t| t.password);
    session.target_server = Some(target);
    Ok(addr)
}

/// Join our own server without placing its password in command history or global cvars.
pub fn connect_hosted(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    addr: SocketAddr,
    password: &str,
    now_secs: f64,
) -> Result<(), String> {
    disconnect(session);
    session.cgame.reset_compat_log();
    session.net = None;
    let net = ensure_client(session, cvars)?;
    net.config_mut()
        .userinfo
        .set("password", password)
        .map_err(|_| "Could not fit the host password in player information.".to_owned())?;
    if let Err(err) = net.connect(addr) {
        session.net = None;
        return Err(err.to_string());
    }
    session.link = LinkState::enter(LinkPhase::Handshake, now_secs);
    session.link.hosted = true;
    session.target_server = Some(addr.to_string());
    Ok(())
}

/// `reconnect` (`CL_Reconnect_f`: `connect <cls.servername>`).
///
/// Like `connect`, a live connection is dropped with a reliable `disconnect` first so the server
/// frees the slot (otherwise it lingers until it times out and can block a full server), and the
/// server label of the connecting screen is restored from the last server name.
pub fn reconnect(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    now_secs: f64,
) -> Result<SocketAddr, String> {
    // `CL_Reconnect_f` checks `cls.servername` before touching the connection.
    let has_server = session
        .net
        .as_ref()
        .and_then(NetClient::server_name)
        .is_some_and(|name| !name.is_empty() && name != "localhost");
    if !has_server || session.link.hosted {
        return Err("Can't reconnect to localhost".to_owned());
    }
    session.download.reset();
    if let Some(net) = session.net.as_mut() {
        // Sends `disconnect` only when connected; the server name is kept for the reconnect.
        let _ = net.disconnect();
    }
    reset_game(session);
    let net = ensure_client(session, cvars)?;
    let addr = net.reconnect().map_err(|e| e.to_string())?;
    let server = net.server_name().map(str::to_owned);
    session.link = LinkState::enter(LinkPhase::Handshake, now_secs);
    session.target_server = server;
    Ok(addr)
}

/// `disconnect`: sends the reliable `disconnect` and tears the level down. The idle client is
/// kept for OOB queries.
pub fn disconnect(session: &mut ClientGameSession) {
    session.download.reset();
    if let Some(net) = session.net.as_mut() {
        let _ = net.disconnect();
    }
    reset_game(session);
    session.target_server = None;
}

/// `Last`: `CL_Shutdown` -> `CL_Disconnect` on quit, menu exit or window close (all end in
/// [`AppExit`]), so the server frees our slot at once instead of keeping a ghost player until
/// `sv_timeout` (#234).
pub fn disconnect_on_exit_system(
    mut exits: MessageReader<AppExit>,
    session: Option<ResMut<ClientGameSession>>,
) {
    if exits.is_empty() {
        return;
    }
    exits.clear();
    if let Some(mut session) = session
        && let Some(net) = session.net.as_mut()
    {
        let _ = net.disconnect();
    }
}

/// `rcon <command...>`.
pub fn rcon(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> Result<(), String> {
    let password = cvars.get_str("rconPassword").unwrap_or_default().to_owned();
    let address = cvars.get_str("rconAddress").unwrap_or_default().to_owned();
    ensure_client(session, cvars)?
        .send_rcon(&password, &args.args_from(1), &address)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `serverstatus [-4|-6] [server]`.
pub fn server_status(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> Result<(), String> {
    let (family, target) = family_and_target(args);
    ensure_client(session, cvars)?
        .send_server_status(target.as_deref(), family)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `ping [-4|-6] <server>`.
pub fn ping(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> Result<(), String> {
    let (family, Some(target)) = family_and_target(args) else {
        return Err("usage: ping [-4|-6] <server>".to_owned());
    };
    ensure_client(session, cvars)?
        .send_ping(&target, family)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `clientinfo` text.
#[must_use]
pub fn clientinfo_text(session: &ClientGameSession) -> String {
    session.net.as_ref().map_or_else(
        || "Not connected to a server\n".to_owned(),
        NetClient::clientinfo_text,
    )
}

/// `configstrings` text.
#[must_use]
pub fn configstrings_text(session: &ClientGameSession) -> String {
    session
        .net
        .as_ref()
        .and_then(NetClient::configstrings_text)
        .unwrap_or_else(|| "Not connected to a server\n".to_owned())
}

/// Prints (possibly multi-line) text to the console.
pub fn print_console(console: &mut MessageWriter<ConsolePrintEvent>, text: &str) {
    if !text.trim().is_empty() {
        console.write(ConsolePrintEvent(text.trim_end().to_owned()));
    }
}
