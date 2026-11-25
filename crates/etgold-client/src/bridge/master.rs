//! Server browser master refresh: `getservers 84` to the master servers, then an OOB
//! `getstatus` to every listed server, on a worker thread so the frame never blocks.

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use bevy::prelude::*;
use etgold_net::{
    MAX_MSGLEN, ServerStatus, UdpTransport, build_getservers_84, build_getstatus,
    parse_getservers_response, parse_status_response,
};
use tracing::warn;

use crate::ui::{ServerBrowserState, ServerEntry};

/// Master servers queried by Refresh (`sv_master1`/`sv_master2` defaults, `PORT_MASTER`).
pub const MASTER_SERVERS: &[&str] = &["master.etlegacy.com:27950", "etmaster.net:27950"];
/// How long to collect `getserversResponse` packets.
const MASTER_WAIT: Duration = Duration::from_millis(1500);
/// How long to wait for `statusResponse` packets after the last `getstatus`.
const STATUS_WAIT: Duration = Duration::from_millis(1500);
/// Gap between `getstatus` sends to avoid a packet burst.
const STATUS_SEND_GAP: Duration = Duration::from_millis(2);

/// Progress message from the refresh worker.
#[derive(Debug)]
pub enum RefreshUpdate {
    /// Master servers listed this many game servers.
    Listed(usize),
    /// A game server answered `getstatus`.
    Status(ServerStatus),
    /// Refresh finished.
    Done {
        /// Servers queried.
        queried: usize,
        /// Servers that answered.
        answered: usize,
    },
    /// Refresh failed.
    Failed(String),
}

/// Running master refresh, if any.
#[derive(Resource, Default)]
pub struct MasterRefresh {
    rx: Option<Mutex<Receiver<RefreshUpdate>>>,
}

impl MasterRefresh {
    /// Starts a refresh on a worker thread (restarting any running one).
    pub fn start(&mut self) {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("etgold-master-refresh".to_owned())
            .spawn(move || run_refresh(&tx));
        match spawned {
            Ok(_) => self.rx = Some(Mutex::new(rx)),
            Err(err) => {
                warn!(%err, "failed to start master refresh thread");
                self.rx = None;
            }
        }
    }

    /// Whether a refresh is in progress.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.rx.is_some()
    }

    /// Takes all pending updates; the refresh ends once the worker hangs up.
    pub fn drain(&mut self) -> Vec<RefreshUpdate> {
        let mut updates = Vec::new();
        let mut finished = false;
        if let Some(rx) = self.rx.as_mut().and_then(|m| m.get_mut().ok()) {
            loop {
                match rx.try_recv() {
                    Ok(update) => updates.push(update),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                }
            }
        }
        if finished {
            self.rx = None;
        }
        updates
    }
}

fn run_refresh(tx: &Sender<RefreshUpdate>) {
    let transport = match UdpTransport::bind_ephemeral_v4() {
        Ok(t) => t,
        Err(err) => {
            let _ = tx.send(RefreshUpdate::Failed(err.to_string()));
            return;
        }
    };

    let query = build_getservers_84();
    let mut asked = 0;
    for master in MASTER_SERVERS {
        let Some(addr) = master
            .to_socket_addrs()
            .ok()
            .and_then(|mut addrs| addrs.find(SocketAddr::is_ipv4))
        else {
            continue;
        };
        if transport.send_to(&query, addr).is_ok() {
            asked += 1;
        }
    }
    if asked == 0 {
        let _ = tx.send(RefreshUpdate::Failed(
            "could not reach any master server".to_owned(),
        ));
        return;
    }

    let mut buf = vec![0u8; MAX_MSGLEN];
    let mut servers: Vec<SocketAddr> = Vec::new();
    let deadline = Instant::now() + MASTER_WAIT;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let Ok(Some((len, _))) = transport.recv_with_timeout(&mut buf, remaining) else {
            break;
        };
        if let Ok(batch) = parse_getservers_response(&buf[..len]) {
            for addr in batch {
                if !servers.contains(&addr) {
                    servers.push(addr);
                }
            }
        }
    }
    if tx.send(RefreshUpdate::Listed(servers.len())).is_err() {
        return;
    }

    let status = build_getstatus(None);
    let mut pending: HashMap<SocketAddr, Instant> = HashMap::new();
    for addr in &servers {
        if transport.send_to(&status, *addr).is_ok() {
            pending.insert(*addr, Instant::now());
        }
        std::thread::sleep(STATUS_SEND_GAP);
    }
    let queried = pending.len();
    let mut answered = 0;
    let deadline = Instant::now() + STATUS_WAIT;
    while !pending.is_empty()
        && let Some(remaining) = deadline.checked_duration_since(Instant::now())
    {
        let Ok(Some((len, from))) = transport.recv_with_timeout(&mut buf, remaining) else {
            break;
        };
        let Some(sent_at) = pending.remove(&from) else {
            continue;
        };
        let ping_ms = u32::try_from(sent_at.elapsed().as_millis()).unwrap_or(u32::MAX);
        if let Ok(st) = parse_status_response(&buf[..len], from, ping_ms) {
            answered += 1;
            if tx.send(RefreshUpdate::Status(st)).is_err() {
                return;
            }
        }
    }
    let _ = tx.send(RefreshUpdate::Done { queried, answered });
}

/// Applies refresh progress to the browser list.
pub fn apply_refresh_update(browser: &mut ServerBrowserState, update: RefreshUpdate) {
    match update {
        RefreshUpdate::Listed(count) => {
            browser.status_message =
                format!("Master servers listed {count} servers; querying status...");
        }
        RefreshUpdate::Status(status) => {
            let entry = ServerEntry::from_server_status(&status);
            match browser
                .servers
                .iter_mut()
                .find(|s| s.address == entry.address)
            {
                Some(slot) => *slot = entry,
                None => browser.servers.push(entry),
            }
        }
        RefreshUpdate::Done { queried, answered } => {
            browser.status_message = format!("{answered} of {queried} servers responded.");
        }
        RefreshUpdate::Failed(reason) => {
            browser.status_message = format!("Master server query failed: {reason}");
        }
    }
}

/// `Update`: drains refresh progress into [`ServerBrowserState`].
pub fn poll_master_refresh_system(
    mut refresh: ResMut<MasterRefresh>,
    mut browser: ResMut<ServerBrowserState>,
) {
    if !refresh.is_running() {
        return;
    }
    for update in refresh.drain() {
        apply_refresh_update(&mut browser, update);
    }
}

#[cfg(test)]
mod tests {
    use etgold_cvar::InfoString;

    use super::*;

    #[test]
    fn status_replies_upsert_browser_rows() {
        let mut browser = ServerBrowserState::default();
        let address: SocketAddr = "127.0.0.1:27960".parse().unwrap();
        let status = |ping_ms| ServerStatus {
            address,
            info: InfoString::parse(r"\sv_hostname\Local\mapname\oasis\fs_game\legacy"),
            players: Vec::new(),
            ping_ms,
        };
        apply_refresh_update(&mut browser, RefreshUpdate::Status(status(40)));
        apply_refresh_update(&mut browser, RefreshUpdate::Status(status(20)));
        assert_eq!(browser.servers.len(), 1);
        assert_eq!(browser.servers[0].ping_ms, 20);
        assert_eq!(browser.servers[0].map_name, "oasis");
        apply_refresh_update(
            &mut browser,
            RefreshUpdate::Done {
                queried: 3,
                answered: 1,
            },
        );
        assert_eq!(browser.status_message, "1 of 3 servers responded.");
    }
}
