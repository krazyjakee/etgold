//! Server browser backend glue (#61): the Refresh / LAN buttons drive
//! [`etgold_net::BrowserService`] (multi-master `getservers` / `getserversExt`, dual-stack
//! sockets, batched `getinfo` pings, LAN broadcast and on-demand `getstatus`), polled once per
//! frame, and every reply is streamed into [`ServerBrowserState`] rows.

use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Instant;

use bevy::prelude::*;
use etgold_net::{BrowserConfig, BrowserEvent, BrowserServer, BrowserService, ServerSource};
use tracing::warn;

use crate::ui::{CvarStore, ServerBrowserState, ServerEntry};

/// Ping shown for servers that did not answer within `cl_maxPing`.
pub const UNREACHABLE_PING_MS: u32 = 999;

/// Lazily created browser service (`Mutex` because the resolver channel is not `Sync`).
#[derive(Resource, Default)]
pub struct MasterRefresh {
    service: Option<Mutex<BrowserService>>,
}

impl MasterRefresh {
    fn service(&mut self, cvars: &CvarStore) -> Option<&mut BrowserService> {
        if self.service.is_none() {
            match BrowserService::new(BrowserConfig::from_cvars(&cvars.0)) {
                Ok(svc) => self.service = Some(Mutex::new(svc)),
                Err(err) => {
                    warn!(%err, "server browser sockets unavailable");
                    return None;
                }
            }
        }
        self.service.as_mut().and_then(|m| m.get_mut().ok())
    }

    /// `globalservers`: query every configured master.
    pub fn start(&mut self, cvars: &CvarStore) -> Result<(), String> {
        let svc = self
            .service(cvars)
            .ok_or_else(|| "network sockets unavailable".to_owned())?;
        svc.refresh_global();
        Ok(())
    }

    /// `localservers`: broadcast to the LAN ports.
    pub fn start_lan(&mut self, cvars: &CvarStore) -> Result<(), String> {
        let svc = self
            .service(cvars)
            .ok_or_else(|| "network sockets unavailable".to_owned())?;
        svc.refresh_lan(Instant::now());
        Ok(())
    }

    /// `getstatus` for the selected row (player list).
    pub fn request_status(&mut self, cvars: &CvarStore, addr: SocketAddr) {
        if let Some(svc) = self.service(cvars) {
            svc.request_status(addr, Instant::now());
        }
    }

    /// Whether a refresh is in progress.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.service
            .as_ref()
            .and_then(|m| m.lock().ok().map(|s| s.is_refreshing()))
            .unwrap_or(false)
    }
}

/// Builds a row from a browser server that has answered `getinfo`.
#[must_use]
pub fn entry_for(server: &BrowserServer) -> Option<ServerEntry> {
    if server.blocked {
        return None;
    }
    let info = server.info.as_ref()?;
    let ping = server.ping_ms().unwrap_or(UNREACHABLE_PING_MS);
    Some(ServerEntry::from_info(server.address, info, ping))
}

fn upsert(browser: &mut ServerBrowserState, entry: ServerEntry) {
    match browser
        .servers
        .iter_mut()
        .find(|s| s.address == entry.address)
    {
        Some(slot) => *slot = entry,
        None => browser.servers.push(entry),
    }
}

/// Applies one [`BrowserEvent`] to the browser rows.
pub fn apply_browser_event(
    browser: &mut ServerBrowserState,
    service_rows: &[BrowserServer],
    event: BrowserEvent,
) {
    let row = |addr: SocketAddr| service_rows.iter().find(|s| s.address == addr);
    match event {
        BrowserEvent::ServerInfo { address, .. } => {
            if let Some(entry) = row(address).and_then(entry_for) {
                upsert(browser, entry);
            }
        }
        BrowserEvent::PingTimedOut(address) => {
            if let Some(slot) = browser.servers.iter_mut().find(|s| s.address == address) {
                slot.ping_ms = UNREACHABLE_PING_MS;
            }
        }
        BrowserEvent::ServerBlocked(address) => {
            browser.servers.retain(|s| s.address != address);
        }
        BrowserEvent::Status(status) => {
            if browser.selected == Some(status.address) {
                browser.selected_players.clone_from(&status.players);
            }
            // Keep the row's measured `getinfo` ping and counts; refresh the player list only.
            if !browser.servers.iter().any(|s| s.address == status.address) {
                upsert(browser, ServerEntry::from_server_status(&status));
            }
        }
        BrowserEvent::MasterFinished {
            master, servers, ..
        } => {
            browser.status_message = format!("{master} listed {servers} servers; pinging...");
        }
        BrowserEvent::RefreshComplete => {
            let answered = service_rows.iter().filter(|s| s.ping_ms().is_some()).count();
            browser.status_message = format!(
                "{answered} of {} servers responded.",
                service_rows.len()
            );
        }
        BrowserEvent::ServerAdded(_) | BrowserEvent::StatusTimedOut(_) => {}
    }
}

/// `Update`: polls the browser sockets and streams rows into [`ServerBrowserState`].
pub fn poll_master_refresh_system(
    mut refresh: ResMut<MasterRefresh>,
    mut browser: ResMut<ServerBrowserState>,
) {
    let Some(svc) = refresh.service.as_mut().and_then(|m| m.get_mut().ok()) else {
        return;
    };
    let events = svc.poll(Instant::now());
    if events.is_empty() {
        return;
    }
    let rows = svc.browser().servers();
    for event in events {
        apply_browser_event(&mut browser, rows, event);
    }
}

/// Drops rows that a new refresh of `source` will re-discover.
pub fn clear_rows_for(browser: &mut ServerBrowserState, refresh: &MasterRefresh, lan: bool) {
    let source = if lan {
        ServerSource::Lan
    } else {
        ServerSource::Global
    };
    let Some(svc) = refresh.service.as_ref().and_then(|m| m.lock().ok()) else {
        browser.servers.clear();
        return;
    };
    let rows = svc.browser().servers();
    browser.servers.retain(|entry| {
        rows.iter()
            .find(|s| s.address == entry.address)
            .is_some_and(|s| s.source != source)
    });
}

#[cfg(test)]
mod tests {
    use etgold_cvar::InfoString;
    use etgold_net::{PingState, ServerStatus, StatusPlayer};

    use super::*;

    fn server(ping: PingState) -> BrowserServer {
        BrowserServer {
            address: "127.0.0.1:27960".parse().unwrap(),
            source: ServerSource::Lan,
            info: Some(InfoString::parse(
                r"\hostname\^1Local\mapname\oasis\game\legacy\clients\5\humans\3\sv_maxclients\20\needpass\1\pure\1",
            )),
            ping,
            blocked: false,
            status: None,
        }
    }

    #[test]
    fn info_replies_stream_rows_with_ping_and_password_flag() {
        let mut browser = ServerBrowserState::default();
        let rows = vec![server(PingState::Replied(42))];
        let address = rows[0].address;
        apply_browser_event(
            &mut browser,
            &rows,
            BrowserEvent::ServerInfo {
                address,
                ping_ms: 42,
            },
        );
        let row = &browser.servers[0];
        assert_eq!(
            (row.ping_ms, row.human_players, row.bot_players, row.max_players),
            (42, 3, 2, 20)
        );
        assert!(row.needs_password && row.pure);
        assert_eq!((row.map_name.as_str(), row.fs_game.as_str()), ("oasis", "legacy"));

        apply_browser_event(&mut browser, &rows, BrowserEvent::PingTimedOut(address));
        assert_eq!(browser.servers[0].ping_ms, UNREACHABLE_PING_MS);
        apply_browser_event(&mut browser, &rows, BrowserEvent::ServerBlocked(address));
        assert!(browser.servers.is_empty());
    }

    #[test]
    fn status_reply_fills_the_selected_player_list() {
        let mut browser = ServerBrowserState::default();
        let rows = vec![server(PingState::Replied(10))];
        let address = rows[0].address;
        browser.selected = Some(address);
        let players = vec![StatusPlayer {
            score: 12,
            ping: 40,
            name: "^2Bob".to_owned(),
        }];
        apply_browser_event(
            &mut browser,
            &rows,
            BrowserEvent::Status(ServerStatus {
                address,
                info: InfoString::parse(r"\sv_hostname\Local\mapname\oasis"),
                players: players.clone(),
                ping_ms: 10,
            }),
        );
        assert_eq!(browser.selected_players, players);
        apply_browser_event(&mut browser, &rows, BrowserEvent::RefreshComplete);
        assert_eq!(browser.status_message, "1 of 1 servers responded.");
    }
}
