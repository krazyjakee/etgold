//! Server browser backend glue (#61): the Refresh / LAN buttons drive
//! [`etgold_net::BrowserService`] (multi-master `getservers` / `getserversExt`, dual-stack
//! sockets, batched `getinfo` pings, LAN broadcast and on-demand `getstatus`), polled once per
//! frame, and every reply is streamed into [`ServerBrowserState`] rows. Raw `getinfo` /
//! `getstatus` info strings, row sources and the refresh time go to
//! [`crate::ui::browser::BrowserExtras`] for the ET:Legacy filters and details pane (#87);
//! [`BrowserPingRequest`] re-pings favourites, recents or a single row.

use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Instant;

use bevy::prelude::*;
use etgold_net::{BrowserConfig, BrowserEvent, BrowserServer, BrowserService, ServerSource};
use tracing::warn;

use crate::ui::browser::BrowserExtras;
use crate::ui::{CvarStore, ServerBrowserState, ServerEntry};

/// Ping (`getinfo`) explicit servers, e.g. favourites, recents or the selected row, optionally
/// also requesting their `getstatus` player list.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct BrowserPingRequest {
    /// Servers to (re-)ping.
    pub addresses: Vec<SocketAddr>,
    /// Also send `getstatus` (player list + full serverinfo).
    pub with_status: bool,
}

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

    /// The service with its [`BrowserConfig`] re-read from the cvars (`sv_master1..5`,
    /// `com_masterServer`, `cl_maxPing`), as `CL_GlobalServers_f` / `CL_LocalServers_f` do on
    /// every refresh.
    fn synced_service(&mut self, cvars: &CvarStore) -> Result<&mut BrowserService, String> {
        let svc = self
            .service(cvars)
            .ok_or_else(|| "network sockets unavailable".to_owned())?;
        svc.set_config(BrowserConfig::from_cvars(&cvars.0));
        Ok(svc)
    }

    /// `globalservers`: query every configured master.
    pub fn start(&mut self, cvars: &CvarStore) -> Result<(), String> {
        self.synced_service(cvars)?.refresh_global();
        Ok(())
    }

    /// `localservers`: broadcast to the LAN ports.
    pub fn start_lan(&mut self, cvars: &CvarStore) -> Result<(), String> {
        self.synced_service(cvars)?.refresh_lan(Instant::now());
        Ok(())
    }

    /// `getstatus` for the selected row (player list).
    pub fn request_status(&mut self, cvars: &CvarStore, addr: SocketAddr) {
        if let Some(svc) = self.service(cvars) {
            svc.request_status(addr, Instant::now());
        }
    }

    /// Re-pings `addrs` (adding them as manual rows when unknown) and optionally requests
    /// their `getstatus`.
    pub fn ping_servers(&mut self, cvars: &CvarStore, addrs: &[SocketAddr], with_status: bool) {
        let Some(svc) = self.service(cvars) else {
            return;
        };
        for &addr in addrs {
            svc.browser_mut().ping_server(addr);
            if with_status {
                svc.request_status(addr, Instant::now());
            }
        }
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
    let mut entry = ServerEntry::from_info(server.address, info, ping);
    entry.etgold_mode = entry.etgold_mode.or(server.etgold_mode);
    entry.etgold_min = entry.etgold_min.or(server.etgold_min);
    Some(entry)
}

fn apply_browser_event_with<'a>(
    browser: &mut ServerBrowserState,
    service_rows: &[BrowserServer],
    lookup: impl Fn(SocketAddr) -> Option<&'a BrowserServer>,
    event: BrowserEvent,
) {
    match event {
        BrowserEvent::ServerInfo { address, .. } => {
            if let Some(entry) = lookup(address).and_then(entry_for) {
                browser.upsert_server(entry);
            }
        }
        BrowserEvent::PingTimedOut(address) => {
            if let Some(slot) = browser.get_server_mut(address) {
                slot.ping_ms = UNREACHABLE_PING_MS;
            }
        }
        BrowserEvent::ServerBlocked(address) => {
            browser.remove_server(address);
            if browser.selected == Some(address) {
                browser.selected = None;
                browser.selected_players.clear();
            }
        }
        BrowserEvent::Status(status) => {
            if browser.selected == Some(status.address) {
                browser.selected_players.clone_from(&status.players);
            }
            // Keep the row's measured `getinfo` ping and counts; refresh the player list and
            // backfill any ETGold handshake metadata present in `statusResponse`.
            if let Some(slot) = browser.get_server_mut(status.address) {
                if slot.etgold_mode.is_none() {
                    slot.etgold_mode = status.etgold_mode;
                }
                if slot.etgold_min.is_none() {
                    slot.etgold_min = status.etgold_min;
                }
            } else {
                browser.upsert_server(ServerEntry::from_server_status(&status));
            }
        }
        BrowserEvent::MasterFinished {
            master, servers, ..
        } => {
            browser.status_message = format!("{master} listed {servers} servers; pinging...");
        }
        BrowserEvent::RefreshComplete => {
            let answered = service_rows
                .iter()
                .filter(|s| s.ping_ms().is_some())
                .count();
            browser.status_message =
                format!("{answered} of {} servers responded.", service_rows.len());
        }
        BrowserEvent::ServerAdded(_) | BrowserEvent::StatusTimedOut(_) => {}
    }
}

/// Applies one [`BrowserEvent`] to the browser rows.
pub fn apply_browser_event(
    browser: &mut ServerBrowserState,
    service_rows: &[BrowserServer],
    event: BrowserEvent,
) {
    apply_browser_event_with(
        browser,
        service_rows,
        |addr| service_rows.iter().find(|s| s.address == addr),
        event,
    );
}

fn record_browser_extras_with<'a>(
    extras: &mut BrowserExtras,
    lookup: impl Fn(SocketAddr) -> Option<&'a BrowserServer>,
    event: &BrowserEvent,
) {
    match event {
        BrowserEvent::ServerInfo { address, .. } => {
            if let Some(row) = lookup(*address) {
                extras.row_sources.insert(row.address, row.source);
                if let Some(info) = &row.info {
                    extras.insert_info(row.address, info.clone());
                }
            }
        }
        BrowserEvent::Status(status) => {
            extras
                .status_infos
                .insert(status.address, status.info.clone());
        }
        BrowserEvent::ServerBlocked(address) => {
            extras.remove_server_info(address);
        }
        BrowserEvent::RefreshComplete => extras.last_refresh = Some(Instant::now()),
        _ => {}
    }
}

/// Records the raw info strings, row source and refresh time of one [`BrowserEvent`].
pub fn record_browser_extras(
    extras: &mut BrowserExtras,
    service_rows: &[BrowserServer],
    event: &BrowserEvent,
) {
    record_browser_extras_with(
        extras,
        |addr| service_rows.iter().find(|s| s.address == addr),
        event,
    );
}

/// `Update`: forwards [`BrowserPingRequest`]s to the browser service.
pub fn handle_browser_ping_requests_system(
    mut requests: MessageReader<BrowserPingRequest>,
    refresh: Option<ResMut<MasterRefresh>>,
    cvars: Res<CvarStore>,
) {
    let Some(mut refresh) = refresh else {
        requests.clear();
        return;
    };
    for req in requests.read() {
        refresh.ping_servers(&cvars, &req.addresses, req.with_status);
    }
}

/// `Update`: polls the browser sockets and streams rows into [`ServerBrowserState`].
pub fn poll_master_refresh_system(
    mut refresh: ResMut<MasterRefresh>,
    mut browser: ResMut<ServerBrowserState>,
    mut extras: Option<ResMut<BrowserExtras>>,
) {
    let Some(svc) = refresh.service.as_mut().and_then(|m| m.get_mut().ok()) else {
        return;
    };
    let events = svc.poll(Instant::now());
    let refreshing = svc.browser().is_refreshing();
    if browser.refreshing != refreshing {
        browser.refreshing = refreshing;
    }
    if events.is_empty() {
        return;
    }
    let svc_browser = svc.browser();
    let rows = svc_browser.servers();
    for event in events {
        if let Some(extras) = extras.as_deref_mut() {
            record_browser_extras_with(extras, |addr| svc_browser.server(addr), &event);
        }
        apply_browser_event_with(&mut browser, rows, |addr| svc_browser.server(addr), event);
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
        browser.clear_servers();
        return;
    };
    let svc_browser = svc.browser();
    browser.retain_servers(|entry| {
        svc_browser
            .server(entry.address)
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
            etgold_mode: None,
            etgold_min: None,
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
            (
                row.ping_ms,
                row.human_players,
                row.bot_players,
                row.max_players
            ),
            (42, 3, 2, 20)
        );
        assert!(row.needs_password && row.pure);
        assert_eq!(
            (row.map_name.as_str(), row.fs_game.as_str()),
            ("oasis", "legacy")
        );

        apply_browser_event(&mut browser, &rows, BrowserEvent::PingTimedOut(address));
        assert_eq!(browser.servers[0].ping_ms, UNREACHABLE_PING_MS);
        browser.selected = Some(address);
        browser.selected_players = vec![StatusPlayer {
            score: 1,
            ping: 2,
            name: "x".to_owned(),
        }];
        apply_browser_event(&mut browser, &rows, BrowserEvent::ServerBlocked(address));
        assert!(browser.servers.is_empty());
        assert_eq!(
            browser.selected, None,
            "a blocked server cannot stay selected"
        );
        assert!(browser.selected_players.is_empty());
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
                etgold_mode: None,
                etgold_min: None,
                punkbuster: false,
            }),
        );
        assert_eq!(browser.selected_players, players);
        apply_browser_event(&mut browser, &rows, BrowserEvent::RefreshComplete);
        assert_eq!(browser.status_message, "1 of 1 servers responded.");
    }

    #[test]
    fn extras_record_info_source_status_and_refresh_time() {
        let mut extras = BrowserExtras::default();
        let rows = vec![server(PingState::Replied(42))];
        let address = rows[0].address;
        record_browser_extras(
            &mut extras,
            &rows,
            &BrowserEvent::ServerInfo {
                address,
                ping_ms: 42,
            },
        );
        assert_eq!(extras.row_sources.get(&address), Some(&ServerSource::Lan));
        assert_eq!(extras.infos[&address].get("humans"), Some("3"));
        record_browser_extras(
            &mut extras,
            &rows,
            &BrowserEvent::Status(ServerStatus {
                address,
                info: InfoString::parse(r"\g_antilag\1"),
                players: Vec::new(),
                ping_ms: 10,
                etgold_mode: None,
                etgold_min: None,
                punkbuster: false,
            }),
        );
        assert_eq!(extras.status_infos[&address].get("g_antilag"), Some("1"));
        assert!(extras.last_refresh.is_none());
        record_browser_extras(&mut extras, &rows, &BrowserEvent::RefreshComplete);
        assert!(extras.last_refresh.is_some());
        record_browser_extras(&mut extras, &rows, &BrowserEvent::ServerBlocked(address));
        assert!(!extras.row_sources.contains_key(&address));
        assert!(!extras.infos.contains_key(&address));
        assert!(!extras.status_infos.contains_key(&address));
    }

    #[test]
    fn etgold_handshake_fields_propagate_from_browser_events() {
        use etgold_net::{EtGoldServerMode, SemVer};

        let mut browser = ServerBrowserState::default();
        let mut srv = server(PingState::Replied(18));
        srv.info = Some(InfoString::parse(
            r"\hostname\ETG Native\mapname\oasis\game\legacy\protocol\84\etgold_mode\native\etgold_min\0.1.5",
        ));
        srv.etgold_mode = Some(EtGoldServerMode::Native);
        srv.etgold_min = Some(SemVer::new(0, 1, 5));
        let address = srv.address;
        let rows = vec![srv];

        apply_browser_event(
            &mut browser,
            &rows,
            BrowserEvent::ServerInfo {
                address,
                ping_ms: 18,
            },
        );
        assert_eq!(browser.servers.len(), 1);
        assert_eq!(
            browser.servers[0].etgold_mode,
            Some(EtGoldServerMode::Native)
        );
        assert_eq!(browser.servers[0].etgold_min, Some(SemVer::new(0, 1, 5)));
    }
}
