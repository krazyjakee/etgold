//! Server Browser favourites/recents list persistence, auto-refresh/ping, and row sorting.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bevy::prelude::*;
use etgold_cvar::{InfoString, strip_colors};
use etgold_net::{ConnectionState, NetClient, ServerSource};

use crate::bridge::ClientGameSession;
use crate::bridge::master::BrowserPingRequest;
use crate::config::ConfigState;
use crate::profile;
use crate::ui::state::{
    CvarStore, ModCompatibility, ServerBrowserActionEvent, ServerBrowserState, ServerEntry,
    ServerSortColumn,
};

use super::SERVER_LIST_STALE_AFTER;
use super::filters::{BrowserFilters, BrowserSource};

/// Per-profile recent servers file (next to [`crate::profile::FAVOURITES_FILE`]).
pub const RECENT_FILE: &str = "recentservers.dat";
/// Number of recent servers kept.
pub const MAX_RECENT: usize = 32;
/// Default server port used when an address is typed without one.
pub const DEFAULT_SERVER_PORT: u16 = 27960;

/// Parses an `ip[:port]` typed by the player (`DEFAULT_SERVER_PORT` when omitted).
#[must_use]
pub fn parse_server_address(text: &str) -> Option<SocketAddr> {
    let text = text.trim();
    let text = text
        .strip_prefix("et://")
        .unwrap_or(text)
        .trim_end_matches('/');
    if let Ok(addr) = text.parse::<SocketAddr>() {
        return Some(addr);
    }
    let ip = text.trim_start_matches('[').trim_end_matches(']');
    ip.parse::<IpAddr>()
        .ok()
        .map(|ip| SocketAddr::new(ip, DEFAULT_SERVER_PORT))
}

/// Parses a favourites / recent servers file: one `address [hostname]` per line.
#[must_use]
pub fn parse_server_list(text: &str) -> Vec<(SocketAddr, String)> {
    let mut out: Vec<(SocketAddr, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            continue;
        }
        let (addr, name) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        if let Some(addr) = parse_server_address(addr)
            && !out.iter().any(|(a, _)| *a == addr)
        {
            out.push((addr, name.trim().to_owned()));
        }
    }
    out
}

/// Serializes a server list for [`parse_server_list`].
#[must_use]
pub fn format_server_list(entries: &[(SocketAddr, String)]) -> String {
    let mut out = String::from("// ETGold server list: <address> <hostname>\n");
    for (addr, name) in entries {
        let name = name.replace(['\n', '\r'], " ");
        if name.trim().is_empty() {
            out.push_str(&format!("{addr}\n"));
        } else {
            out.push_str(&format!("{addr} {}\n", name.trim()));
        }
    }
    out
}

/// Moves `addr` to the front of the recent list (deduplicated, capped at [`MAX_RECENT`]).
pub fn push_recent(recent: &mut Vec<(SocketAddr, String)>, addr: SocketAddr, name: &str) {
    let previous = recent
        .iter()
        .position(|(a, _)| *a == addr)
        .map(|i| recent.remove(i).1);
    let name = if name.trim().is_empty() {
        previous.unwrap_or_default()
    } else {
        name.to_owned()
    };
    recent.insert(0, (addr, name));
    recent.truncate(MAX_RECENT);
}

/// Browser state not held by [`ServerBrowserState`]: tabs, ET:Legacy filters, per-server info
/// and the persisted favourites / recents.
#[derive(Resource, Debug, Default)]
pub struct BrowserExtras {
    /// Active source tab.
    pub source: BrowserSource,
    /// ET:Legacy filters.
    pub filters: BrowserFilters,
    /// Whether the advanced filter panel is expanded.
    pub show_filters: bool,
    /// Latest `getinfo` reply per server.
    pub infos: HashMap<SocketAddr, InfoString>,
    /// Latest `getstatus` serverinfo per server.
    pub status_infos: HashMap<SocketAddr, InfoString>,
    /// Where each row came from (master, LAN, manual ping).
    pub row_sources: HashMap<SocketAddr, ServerSource>,
    /// Recently joined servers, newest first.
    pub recent: Vec<(SocketAddr, String)>,
    /// Last known hostname of favourites (shown before they answer).
    pub favourite_names: HashMap<SocketAddr, String>,
    /// When the last refresh finished.
    pub last_refresh: Option<Instant>,
    /// "Add favourite" address input.
    pub add_favourite_input: String,
    /// Feedback for the add-favourite field.
    pub add_favourite_status: String,
    /// Whether the "Connect to IP" modal window is open.
    pub show_connect_to_ip: bool,
    /// Whether the "Server Info" modal window is open.
    pub show_server_info: bool,
    pub(super) persisted: Option<PersistedLists>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PersistedLists {
    favourites_path: PathBuf,
    recent_path: PathBuf,
    favourites: Vec<(SocketAddr, String)>,
    recent: Vec<(SocketAddr, String)>,
}

impl BrowserExtras {
    /// Toggles the "Connect to IP" modal, closing "Server Info" if opening.
    pub fn toggle_connect_to_ip(&mut self) {
        self.show_connect_to_ip = !self.show_connect_to_ip;
        if self.show_connect_to_ip {
            self.show_server_info = false;
        }
    }

    /// Toggles the "Server Info" modal, closing "Connect to IP" if opening.
    pub fn toggle_server_info(&mut self) {
        self.show_server_info = !self.show_server_info;
        if self.show_server_info {
            self.show_connect_to_ip = false;
        }
    }

    /// Closes both browser modal drawers.
    pub fn close_modals(&mut self) {
        self.show_connect_to_ip = false;
        self.show_server_info = false;
    }

    /// Display name of a favourite / recent server without a live row.
    #[must_use]
    pub fn known_name(&self, addr: SocketAddr) -> Option<&str> {
        self.favourite_names
            .get(&addr)
            .map(String::as_str)
            .or_else(|| {
                self.recent
                    .iter()
                    .find(|(a, _)| *a == addr)
                    .map(|(_, n)| n.as_str())
            })
            .filter(|n| !n.is_empty())
    }

    fn favourites_snapshot(&self, browser: &ServerBrowserState) -> Vec<(SocketAddr, String)> {
        let mut favs: Vec<(SocketAddr, String)> = browser
            .favorites
            .iter()
            .map(|&addr| {
                let name = browser
                    .servers
                    .iter()
                    .find(|s| s.address == addr)
                    .map(|s| s.hostname.clone())
                    .or_else(|| self.favourite_names.get(&addr).cloned())
                    .unwrap_or_default();
                (addr, name)
            })
            .collect();
        favs.sort_by_key(|(a, _)| a.to_string());
        favs
    }
}

/// fresh master server list (Internet tab and either empty or older than
/// [`SERVER_LIST_STALE_AFTER`]).
#[must_use]
pub fn should_auto_refresh_master_list(
    source: BrowserSource,
    servers_empty: bool,
    elapsed_since_refresh: Option<Duration>,
) -> bool {
    if source != BrowserSource::Internet {
        return false;
    }
    servers_empty || elapsed_since_refresh.is_some_and(|d| d >= SERVER_LIST_STALE_AFTER)
}

/// Returns `true` when `browser.servers` holds no Internet (`Global`) rows (ignoring `Lan` and
/// `Manual` favourite/recent rows).
#[must_use]
pub fn internet_servers_empty(browser: &ServerBrowserState, extras: &BrowserExtras) -> bool {
    !browser.servers.iter().any(|s| {
        !matches!(
            extras.row_sources.get(&s.address),
            Some(ServerSource::Lan | ServerSource::Manual)
        )
    })
}

/// Returns `true` when `browser.servers` holds no LAN rows.
#[must_use]
pub(super) fn lan_servers_empty(browser: &ServerBrowserState, extras: &BrowserExtras) -> bool {
    !browser
        .servers
        .iter()
        .any(|s| extras.row_sources.get(&s.address) == Some(&ServerSource::Lan))
}

/// Saved addresses for `Favourites` / `Recent` that are not currently cached in `browser.servers`.
pub(super) fn uncached_saved_addresses(
    source: BrowserSource,
    browser: &ServerBrowserState,
    extras: &BrowserExtras,
) -> Vec<SocketAddr> {
    let candidates: Vec<SocketAddr> = match source {
        BrowserSource::Favourites => browser.favorites.iter().copied().collect(),
        BrowserSource::Recent => extras.recent.iter().map(|(a, _)| *a).collect(),
        BrowserSource::Internet | BrowserSource::Lan => return Vec::new(),
    };
    candidates
        .into_iter()
        .filter(|addr| !browser.servers.iter().any(|s| s.address == *addr))
        .collect()
}

/// `OnEnter(UiScreen::ServerBrowser)`: automatically triggers a master server list refresh when
/// the Internet server list is empty or stale so clicking `PLAY` never opens an empty browser
/// (#120).
pub fn auto_refresh_server_browser_on_enter_system(
    mut browser: ResMut<ServerBrowserState>,
    extras: Res<BrowserExtras>,
    mut actions: MessageWriter<ServerBrowserActionEvent>,
) {
    if should_auto_refresh_master_list(
        extras.source,
        internet_servers_empty(&browser, &extras),
        extras.last_refresh.map(|at| at.elapsed()),
    ) {
        browser.status_message = "Querying Protocol 84 master servers...".to_owned();
        actions.write(ServerBrowserActionEvent::RefreshMasterList);
    }
}

/// `OnEnter(UiScreen::ServerBrowser)`: triggers a LAN scan when entering on the Local tab with
/// no LAN rows, or pings uncached Favourites / Recent servers so they populate live info promptly.
pub fn auto_ping_saved_servers_on_enter_system(
    mut browser: ResMut<ServerBrowserState>,
    extras: Res<BrowserExtras>,
    mut actions: MessageWriter<ServerBrowserActionEvent>,
    mut pings: MessageWriter<BrowserPingRequest>,
) {
    match extras.source {
        BrowserSource::Internet => {}
        BrowserSource::Lan => {
            if lan_servers_empty(&browser, &extras) {
                browser.status_message = "Searching the local network...".to_owned();
                actions.write(ServerBrowserActionEvent::RefreshLan);
            }
        }
        BrowserSource::Favourites | BrowserSource::Recent => {
            let missing = uncached_saved_addresses(extras.source, &browser, &extras);
            if !missing.is_empty() {
                pings.write(BrowserPingRequest {
                    addresses: missing,
                    with_status: false,
                });
            }
        }
    }
}

pub(super) fn read_list(path: &Path) -> Vec<(SocketAddr, String)> {
    std::fs::read_to_string(path)
        .map(|t| parse_server_list(&t))
        .unwrap_or_default()
}

pub(super) fn write_list(path: &Path, entries: &[(SocketAddr, String)]) {
    if let Some(dir) = path.parent()
        && let Err(err) = std::fs::create_dir_all(dir)
    {
        warn!(path = %dir.display(), %err, "cannot create profile folder");
        return;
    }
    if let Err(err) = std::fs::write(path, format_server_list(entries)) {
        warn!(path = %path.display(), %err, "cannot write server list");
    }
}

/// Resolves the persistence file path for browser lists (`favourites.dat` / `recentservers.dat`)
/// under the base game (`etmain`) directory so favourites and recently joined servers persist
/// across `fs_game` mod switches (e.g. joining a `legacy` server and later returning to `etmain`
/// or restarting). Falls back to `<fs_homepath>/etmain/<file>` when no `cl_profile` is active yet
/// (#318).
#[must_use]
pub fn browser_list_file(cvars: &etgold_cvar::CvarRegistry, file: &str) -> Option<PathBuf> {
    let home = cvars
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|h| !h.is_empty())?;
    let base_dir = Path::new(home).join(crate::net_features::sysinfo::BASE_GAME);
    if let Some(name) = profile::active_profile(cvars) {
        Some(profile::profile_dir(&base_dir, &name).join(file))
    } else {
        Some(base_dir.join(file))
    }
}

/// Legacy mod-scoped path (`<fs_homepath>/<fs_game>/profiles/<name>/<file>`) used for one-way
/// migration when `fs_game` differs from `etmain`.
fn legacy_mod_list_file(
    cvars: &etgold_cvar::CvarRegistry,
    file: &str,
    canonical_path: &Path,
) -> Option<PathBuf> {
    profile::active_profile_file(cvars, file)
        .or_else(|| crate::cmd::home_game_dir(cvars).map(|dir| dir.join(file)))
        .filter(|p| p != canonical_path)
}

/// `Update`: loads the active profile's favourites / recents once the configs have run, and
/// writes them back whenever they change.
pub fn persist_browser_lists_system(
    cvars: Res<CvarStore>,
    config: Option<Res<ConfigState>>,
    mut browser: ResMut<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    mut pending_save: Local<bool>,
) {
    if browser.is_changed() || extras.is_changed() {
        *pending_save = true;
    }
    if !config.is_some_and(|c| c.is_loaded()) {
        return;
    }
    let (Some(favourites_path), Some(recent_path)) = (
        browser_list_file(&cvars.0, profile::FAVOURITES_FILE),
        browser_list_file(&cvars.0, RECENT_FILE),
    ) else {
        return;
    };

    let stale = extras
        .persisted
        .as_ref()
        .is_none_or(|p| p.favourites_path != favourites_path || p.recent_path != recent_path);
    if stale {
        let switched_profile = extras.persisted.as_ref().is_some_and(|prev| {
            prev.recent_path
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                == Some(std::ffi::OsStr::new(profile::PROFILES_DIR))
        });

        let disk_favourites = read_list(&favourites_path);
        let mut favourites = disk_favourites.clone();
        if let Some(mod_fav) =
            legacy_mod_list_file(&cvars.0, profile::FAVOURITES_FILE, &favourites_path)
        {
            for (addr, name) in read_list(&mod_fav) {
                if !favourites.iter().any(|(a, _)| *a == addr) {
                    favourites.push((addr, name));
                }
            }
        }

        let disk_recent = read_list(&recent_path);
        let mut merged_recent = disk_recent.clone();
        if let Some(mod_recent) = legacy_mod_list_file(&cvars.0, RECENT_FILE, &recent_path) {
            for (addr, name) in read_list(&mod_recent) {
                if !merged_recent.iter().any(|(a, _)| *a == addr) {
                    merged_recent.push((addr, name));
                }
            }
            merged_recent.truncate(MAX_RECENT);
        }

        let pre_load_recent = std::mem::take(&mut extras.recent);
        if switched_profile {
            browser.favorites = favourites.iter().map(|(a, _)| *a).collect();
            extras.favourite_names = favourites
                .iter()
                .filter(|(_, n)| !n.is_empty())
                .cloned()
                .collect();
            extras.recent = merged_recent;
        } else {
            for (addr, _) in &favourites {
                browser.favorites.insert(*addr);
            }
            for (addr, name) in &favourites {
                if !name.is_empty() {
                    extras
                        .favourite_names
                        .entry(*addr)
                        .or_insert_with(|| name.clone());
                }
            }
            // Preserve any server already recorded in memory before the disk list loaded (e.g.
            // `+connect` or joining before config load settled) by merging newest-first (#318).
            for (addr, name) in pre_load_recent.into_iter().rev() {
                push_recent(&mut merged_recent, addr, &name);
            }
            extras.recent = merged_recent;
        }

        if extras.recent != disk_recent {
            write_list(&recent_path, &extras.recent);
        }
        let favourites = extras.favourites_snapshot(&browser);
        let mut disk_fav_addrs: Vec<SocketAddr> = disk_favourites.iter().map(|(a, _)| *a).collect();
        disk_fav_addrs.sort_by_key(ToString::to_string);
        if favourites.iter().map(|(a, _)| *a).ne(disk_fav_addrs) {
            write_list(&favourites_path, &favourites);
        }
        let recent = extras.recent.clone();
        extras.persisted = Some(PersistedLists {
            favourites_path,
            recent_path,
            favourites,
            recent,
        });
        *pending_save = false;
        return;
    }

    if !*pending_save {
        return;
    }
    *pending_save = false;
    let favourites = extras.favourites_snapshot(&browser);
    let recent = extras.recent.clone();
    let Some(saved) = extras.persisted.clone() else {
        return;
    };
    // Only addresses (and names of favourites) matter; ignore hostname churn of live rows.
    let fav_changed = saved
        .favourites
        .iter()
        .map(|(a, _)| a)
        .ne(favourites.iter().map(|(a, _)| a));
    if fav_changed {
        write_list(&favourites_path, &favourites);
    }
    if saved.recent != recent {
        write_list(&recent_path, &recent);
    }
    if fav_changed || saved.recent != recent {
        for (addr, name) in &favourites {
            if !name.is_empty() {
                extras.favourite_names.insert(*addr, name.clone());
            }
        }
        extras.persisted = Some(PersistedLists {
            favourites_path,
            recent_path,
            favourites,
            recent,
        });
    }
}

/// `Update`: records the server the client joined in the recent list (as soon as connected,
/// primed, or active, and refreshes the hostname once `CS_SERVERINFO` arrives, #318).
pub fn track_recent_server_system(
    session: Option<Res<ClientGameSession>>,
    browser: Res<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    mut last: Local<Option<(SocketAddr, String)>>,
) {
    let active = session.as_deref().and_then(|s| {
        s.net
            .as_ref()
            .filter(|n| {
                matches!(
                    n.state(),
                    ConnectionState::Connected | ConnectionState::Primed | ConnectionState::Active
                )
            })
            .and_then(NetClient::server_addr)
            .map(etgold_net::browser::canonical)
            .map(|addr| (addr, s.cgame.state.match_info.hostname.clone()))
    });
    match active {
        Some((addr, hostname)) => {
            let resolved_name = if hostname.is_empty() {
                browser
                    .servers
                    .iter()
                    .find(|s| s.address == addr)
                    .map(|s| s.hostname.clone())
                    .or_else(|| extras.known_name(addr).map(str::to_owned))
                    .unwrap_or_default()
            } else {
                hostname
            };
            let need_record = match last.as_ref() {
                None => true,
                Some((prev_addr, prev_name)) => {
                    *prev_addr != addr || (!resolved_name.is_empty() && *prev_name != resolved_name)
                }
            };
            if need_record {
                *last = Some((addr, resolved_name.clone()));
                push_recent(&mut extras.recent, addr, &resolved_name);
            }
        }
        None => *last = None,
    }
}

pub(super) fn placeholder_entry(addr: SocketAddr, name: Option<&str>) -> ServerEntry {
    ServerEntry {
        address: addr,
        hostname: name.map_or_else(|| addr.to_string(), str::to_owned),
        map_name: "?".to_owned(),
        fs_game: String::new(),
        human_players: 0,
        bot_players: 0,
        max_players: 0,
        ping_ms: crate::bridge::master::UNREACHABLE_PING_MS,
        pure: false,
        needs_password: false,
        compatibility: ModCompatibility::Compatible,
    }
}

/// `gametype` of `addr` from its `getinfo` reply.
pub(super) fn server_gametype(extras: &BrowserExtras, addr: SocketAddr) -> Option<i32> {
    extras
        .infos
        .get(&addr)
        .and_then(|i| i.get("gametype"))
        .and_then(|v| v.trim().parse::<i32>().ok())
}

/// Stable sort of browser rows by `column` (every column, every source tab); `gametype` looks up
/// a server's `g_gametype` (unknown types sort last when ascending).
pub fn sort_rows(
    rows: &mut [ServerEntry],
    column: ServerSortColumn,
    ascending: bool,
    gametype: impl Fn(SocketAddr) -> Option<i32>,
) {
    let order = |ord: std::cmp::Ordering| if ascending { ord } else { ord.reverse() };
    match column {
        ServerSortColumn::Ping => rows.sort_by(|a, b| order(a.ping_ms.cmp(&b.ping_ms))),
        ServerSortColumn::Players => rows.sort_by(|a, b| {
            order(
                a.human_players
                    .cmp(&b.human_players)
                    .then_with(|| a.total_players().cmp(&b.total_players())),
            )
        }),
        ServerSortColumn::Name => {
            rows.sort_by_cached_key(|s| strip_colors(&s.hostname).to_ascii_lowercase());
            if !ascending {
                rows.reverse();
            }
        }
        ServerSortColumn::Map => {
            rows.sort_by_cached_key(|s| s.map_name.to_ascii_lowercase());
            if !ascending {
                rows.reverse();
            }
        }
        ServerSortColumn::Mod => {
            rows.sort_by_cached_key(|s| s.fs_game.to_ascii_lowercase());
            if !ascending {
                rows.reverse();
            }
        }
        ServerSortColumn::GameType => {
            rows.sort_by_cached_key(|s| gametype(s.address).unwrap_or(i32::MAX));
            if !ascending {
                rows.reverse();
            }
        }
    }
}

/// Rows shown for the active tab, after every filter and the active sort.
#[must_use]
pub fn visible_rows(browser: &ServerBrowserState, extras: &BrowserExtras) -> Vec<ServerEntry> {
    let mut rows = unsorted_visible_rows(browser, extras);
    // Internet / LAN rows arrive sorted by `filtered_and_sorted` except for the gametype column,
    // which needs the `getinfo` replies; Favourites / Recent are sorted here.
    if extras.source == BrowserSource::Favourites
        || extras.source == BrowserSource::Recent
        || browser.sort_by == ServerSortColumn::GameType
    {
        sort_rows(&mut rows, browser.sort_by, browser.sort_ascending, |addr| {
            server_gametype(extras, addr)
        });
    }
    rows
}

fn unsorted_visible_rows(browser: &ServerBrowserState, extras: &BrowserExtras) -> Vec<ServerEntry> {
    match extras.source {
        BrowserSource::Internet | BrowserSource::Lan => {
            let want_lan = extras.source == BrowserSource::Lan;
            browser
                .filtered_and_sorted()
                .into_iter()
                .filter(|s| {
                    let lan = extras.row_sources.get(&s.address) == Some(&ServerSource::Lan);
                    let manual = extras.row_sources.get(&s.address) == Some(&ServerSource::Manual);
                    (lan == want_lan) && !manual
                })
                .filter(|s| extras.filters.passes(s, extras.infos.get(&s.address)))
                .cloned()
                .collect()
        }
        BrowserSource::Favourites | BrowserSource::Recent => {
            let addrs: Vec<SocketAddr> = if extras.source == BrowserSource::Favourites {
                let mut favs: Vec<SocketAddr> = browser.favorites.iter().copied().collect();
                favs.sort_by_key(ToString::to_string);
                favs
            } else {
                extras.recent.iter().map(|(a, _)| *a).collect()
            };
            let mut by_addr: HashMap<SocketAddr, &ServerEntry> =
                HashMap::with_capacity(browser.servers.len());
            for server in &browser.servers {
                by_addr.entry(server.address).or_insert(server);
            }
            let needle = browser.search_text.trim().to_ascii_lowercase();
            addrs
                .into_iter()
                .map(|addr| {
                    by_addr
                        .get(&addr)
                        .copied()
                        .cloned()
                        .unwrap_or_else(|| placeholder_entry(addr, extras.known_name(addr)))
                })
                .filter(|s| {
                    needle.is_empty()
                        || strip_colors(&s.hostname)
                            .to_ascii_lowercase()
                            .contains(&needle)
                        || s.map_name.to_ascii_lowercase().contains(&needle)
                        || s.fs_game.to_ascii_lowercase().contains(&needle)
                })
                .collect()
        }
    }
}

/// Zero-allocation ASCII case-insensitive string comparator for sorting server info keys.
pub(super) fn cmp_ascii_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
        .then_with(|| a.cmp(b))
}
