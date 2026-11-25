//! Message of the day (#107), after ET:Legacy `src/client/cl_main.c` (`CL_RequestMotd`,
//! `CL_MotdPacket`, `com_motd`, `com_motdServer`, `com_motdString`).
//!
//! When the server browser opens (and `com_motd 1`), a `getmotd` query goes to
//! `com_motdServer` (default `motd.etlegacy.com:27951`) from a background thread; the reply's
//! `motd` value, checked against the random challenge, lands in `com_motdString` and is shown at
//! the bottom of the browser and printed to the console. One request per session.

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_net::oob::{MOTD_SERVER_NAME, PORT_MOTD, build_getmotd, parse_motd_response};
use tracing::debug;

use crate::i18n::tr;
use crate::ui::theme::{egui_colors, quake_colored_layout_job};
use crate::ui::{ConsoleState, CvarStore, UiScreen};

/// How long to wait for the reply.
pub const MOTD_TIMEOUT: Duration = Duration::from_secs(3);

/// Registers `com_motd`, `com_motdServer` and `com_motdString`.
pub fn register_motd_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register("com_motd", "1", CvarFlags::ARCHIVE);
    let _ = reg.register("com_motdServer", MOTD_SERVER_NAME, CvarFlags::ARCHIVE);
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

/// Random-enough decimal challenge (`rand()` in ET:Legacy).
fn make_challenge() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    (nanos ^ std::process::id().rotate_left(16)).to_string()
}

/// Sends `getmotd` and waits for a matching `motd` reply (background thread only).
fn request_motd(server: &str) -> Result<String, String> {
    let (host, port) = motd_target(server);
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("couldn't resolve {host}: {e}"))?
        .next()
        .ok_or_else(|| format!("couldn't resolve {host}"))?;
    let bind: SocketAddr = if addr.is_ipv4() {
        "0.0.0.0:0".parse().map_err(|_| "bind")?
    } else {
        "[::]:0".parse().map_err(|_| "bind")?
    };
    let socket = UdpSocket::bind(bind).map_err(|e| e.to_string())?;
    let challenge = make_challenge();
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let packet = build_getmotd(&challenge, env!("CARGO_PKG_VERSION"), &platform);
    socket.send_to(&packet, addr).map_err(|e| e.to_string())?;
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

/// `com_motd*` cvars, the request on browser open and the browser footer.
pub struct EtMotdPlugin;

impl Plugin for EtMotdPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<MotdState>()
            .add_systems(Startup, register_motd_system)
            .add_systems(OnEnter(UiScreen::ServerBrowser), request_motd_system)
            .add_systems(Update, poll_motd_system)
            .add_systems(EguiPrimaryContextPass, render_motd_system);
    }
}

fn register_motd_system(mut cvars: ResMut<CvarStore>) {
    register_motd_cvars(&mut cvars.0);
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

/// Footer line under the server browser.
fn render_motd_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    state: Res<MotdState>,
) {
    if *screen.get() != UiScreen::ServerBrowser {
        return;
    }
    let Some(text) = &state.text else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    egui::Area::new(egui::Id::new("etgold_motd"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -8.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::window(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{}:", tr("Message of the day")))
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.label(quake_colored_layout_job(
                        text,
                        egui::FontId::proportional(13.5),
                        egui_colors::TEXT_PARCHMENT,
                    ));
                });
            });
        });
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
    }

    #[test]
    fn motd_cvars_default_on_with_etlegacy_server() {
        let mut reg = CvarRegistry::new();
        register_motd_cvars(&mut reg);
        assert_eq!(reg.get_bool("com_motd"), Some(true));
        assert_eq!(reg.get_str("com_motdServer"), Some(MOTD_SERVER_NAME));
        assert_eq!(reg.get_str("com_motdString"), Some(""));
    }
}
