//! Message of the day (#107, #318), after `CL_RequestMotd` / `CL_MotdPacket` (`com_motd`,
//! `com_motdServer`, `com_motdString`).
//!
//! `com_motdServer` defaults to empty so ETGold never queries ET:Legacy's `motd.etlegacy.com`
//! server (even if imported from an `etconfig.cfg`). When an ETGold-hosted MOTD server is
//! configured (and `com_motd 1`), a `getmotd` query runs once per session from a background
//! thread; otherwise the Server Browser displays `"Coming soon"`.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_net::oob::{MOTD_SERVER_NAME, PORT_MOTD, build_getmotd, parse_motd_response};
use tracing::debug;

use crate::ui::{ConsoleState, CvarStore, UiScreen};

/// How long to wait for the reply.
pub const MOTD_TIMEOUT: Duration = Duration::from_secs(3);

/// Registers `com_motd`, `com_motdServer` and `com_motdString`.
pub fn register_motd_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register("com_motd", "1", CvarFlags::ARCHIVE | CvarFlags::PROTECTED);
    let _ = reg.register(
        "com_motdServer",
        MOTD_SERVER_NAME,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register("com_motdString", "", CvarFlags::ROM);
}

/// `host[:port]` with [`PORT_MOTD`] as the default port.
#[must_use]
pub fn motd_target(server: &str) -> (String, u16) {
    let server = server.trim();
    if let Ok(addr) = server.parse::<SocketAddr>() {
        return (addr.ip().to_string(), addr.port());
    }
    match server.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            (host.to_owned(), port.parse().unwrap_or(PORT_MOTD))
        }
        _ => (server.trim_matches(['[', ']']).to_owned(), PORT_MOTD),
    }
}

/// Unpredictable decimal challenge (`rand()` in ET:Legacy): OS-seeded [`RandomState`] keys
/// mixed with the clock, so a spoofed reply cannot guess it from the time and pid.
fn make_challenge() -> String {
    let mut hasher = RandomState::new().build_hasher();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    hasher.write_u128(nanos);
    (hasher.finish() & u64::from(u32::MAX)).to_string()
}

/// Resolved MOTD addresses, IPv4 first: an IPv4-only host often still gets an AAAA record
/// first, and the IPv6 send then fails.
fn ordered_targets(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut addrs: Vec<SocketAddr> = addrs.into_iter().collect();
    addrs.sort_by_key(|a| !a.is_ipv4());
    addrs.dedup();
    addrs
}

/// Binds a socket of `addr`'s family and sends `packet` to it.
fn send_motd_query(addr: SocketAddr, packet: &[u8]) -> std::io::Result<UdpSocket> {
    let bind = if addr.is_ipv4() {
        SocketAddr::from(([0, 0, 0, 0], 0))
    } else {
        SocketAddr::from(([0u16; 8], 0))
    };
    let socket = UdpSocket::bind(bind)?;
    socket.send_to(packet, addr)?;
    Ok(socket)
}

/// Sends `getmotd` and waits for a matching `motd` reply (background thread only).
fn request_motd(server: &str) -> Result<String, String> {
    let (host, port) = motd_target(server);
    let targets = ordered_targets(
        (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| format!("couldn't resolve {host}: {e}"))?,
    );
    let challenge = make_challenge();
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let packet = build_getmotd(&challenge, env!("CARGO_PKG_VERSION"), &platform);
    // Use the first address this host can actually reach.
    let mut last_err = format!("couldn't resolve {host}");
    let mut sent = None;
    for target in targets {
        match send_motd_query(target, &packet) {
            Ok(socket) => {
                sent = Some((socket, target));
                break;
            }
            Err(err) => last_err = format!("{target}: {err}"),
        }
    }
    let (socket, addr) = sent.ok_or(last_err)?;
    let deadline = Instant::now() + MOTD_TIMEOUT;
    let mut buf = [0u8; 2048];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("no reply".to_owned());
        }
        socket
            .set_read_timeout(Some(left))
            .map_err(|e| e.to_string())?;
        match socket.recv_from(&mut buf) {
            Ok((n, from)) if from == addr => {
                if let Some(motd) = parse_motd_response(&buf[..n], &challenge) {
                    return Ok(motd);
                }
            }
            Ok(_) => {}
            Err(_) => return Err("no reply".to_owned()),
        }
    }
}

/// MOTD request state.
#[derive(Resource, Default)]
pub struct MotdState {
    /// A request was made this session.
    pub requested: bool,
    pending: Option<Mutex<Receiver<Result<String, String>>>>,
    /// Latest MOTD (Quake colour codes).
    pub text: Option<String>,
}

/// `com_motd*` cvars and the MOTD request on server browser open (rendered inside the browser's
/// `MESSAGE OF THE DAY` subwindow).
pub struct EtMotdPlugin;

impl Plugin for EtMotdPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MotdState>()
            .add_systems(Startup, register_motd_system)
            .add_systems(OnEnter(UiScreen::ServerBrowser), request_motd_system)
            .add_systems(Update, poll_motd_system);
    }
}

fn register_motd_system(mut cvars: ResMut<CvarStore>) {
    register_motd_cvars(&mut cvars.0);
}

/// Returns `true` when `server` is empty or points to ET:Legacy's MOTD host (`etlegacy.com`),
/// which ETGold must never query (#318).
#[must_use]
pub fn is_unconfigured_or_legacy_motd_server(server: &str) -> bool {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return true;
    }
    let (host, _) = motd_target(trimmed);
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    host_lower.is_empty()
        || host_lower == "etlegacy.com"
        || host_lower.ends_with(".etlegacy.com")
}

fn request_motd_system(cvars: Res<CvarStore>, mut state: ResMut<MotdState>) {
    if state.requested || !cvars.0.get_bool("com_motd").unwrap_or(false) {
        return;
    }
    let server = cvars
        .0
        .get_str("com_motdServer")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(MOTD_SERVER_NAME)
        .to_owned();
    state.requested = true;
    if is_unconfigured_or_legacy_motd_server(&server) {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("etgold-motd".to_owned())
        .spawn(move || {
            let _ = tx.send(request_motd(&server));
        });
    if spawned.is_ok() {
        state.pending = Some(Mutex::new(rx));
    }
}

fn poll_motd_system(
    mut state: ResMut<MotdState>,
    mut cvars: ResMut<CvarStore>,
    mut console: ResMut<ConsoleState>,
) {
    let result = match state
        .pending
        .as_ref()
        .map(|rx| rx.lock().map(|rx| rx.try_recv()))
    {
        Some(Ok(Ok(result))) => result,
        Some(Ok(Err(TryRecvError::Empty))) | None => return,
        Some(_) => Err("request thread stopped".to_owned()),
    };
    state.pending = None;
    match result {
        Ok(motd) if !motd.trim().is_empty() => {
            console.push_line(format!("MOTD: {motd}"));
            let _ = cvars.0.force_set("com_motdString", &motd);
            state.text = Some(motd);
        }
        Ok(_) => {}
        Err(err) => debug!("MOTD: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motd_server_targets() {
        assert_eq!(
            motd_target("motd.etlegacy.com"),
            ("motd.etlegacy.com".to_owned(), 27951)
        );
        assert_eq!(
            motd_target("example.org:1234"),
            ("example.org".to_owned(), 1234)
        );
        assert_eq!(motd_target("1.2.3.4:99"), ("1.2.3.4".to_owned(), 99));
        assert_eq!(motd_target("[::1]:5000"), ("::1".to_owned(), 5000));
        assert_eq!(motd_target("::1"), ("::1".to_owned(), PORT_MOTD));
        assert!(make_challenge().chars().all(|c| c.is_ascii_digit()));
        assert_ne!(make_challenge(), make_challenge());
    }

    #[test]
    fn ipv4_motd_addresses_are_tried_first() {
        let v6: SocketAddr = "[2001:db8::1]:27951".parse().unwrap();
        let v4: SocketAddr = "192.0.2.1:27951".parse().unwrap();
        assert_eq!(ordered_targets([v6, v4, v6]), vec![v4, v6]);
        assert!(ordered_targets(std::iter::empty()).is_empty());
    }

    #[test]
    fn motd_cvars_default_empty_and_block_etlegacy_server() {
        let mut reg = CvarRegistry::new();
        register_motd_cvars(&mut reg);
        assert_eq!(reg.get_bool("com_motd"), Some(true));
        assert_eq!(reg.get_str("com_motdServer"), Some(""));
        assert_eq!(reg.get_str("com_motdString"), Some(""));
        assert!(is_unconfigured_or_legacy_motd_server(""));
        assert!(is_unconfigured_or_legacy_motd_server("motd.etlegacy.com"));
        assert!(is_unconfigured_or_legacy_motd_server(
            "MOTD.ETLEGACY.COM:27951"
        ));
        assert!(!is_unconfigured_or_legacy_motd_server("motd.etgold.org"));
    }
}
