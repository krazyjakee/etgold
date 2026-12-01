//! Visible server rows: filtering, sorting and the per-frame row cache.

use super::*;

/// Cached filtered & sorted server rows so we don't re-filter, re-sort, and clone every
/// `ServerEntry` on every frame when neither the server list nor filters changed.
#[derive(Default)]
pub struct BrowserRowCache {
    pub(super) rows: Vec<ServerEntry>,
    pub(super) valid: bool,
}

impl BrowserRowCache {
    /// Invalidates the cached rows whenever the browser is off-screen or its source data changed.
    ///
    /// Must run on every frame (including while `InGame` / `Connecting` / `MainMenu`) before any
    /// early return so Bevy's per-system change-detection tick never swallows updates to
    /// [`ServerBrowserState`] or [`BrowserExtras`] that happened off the Server Browser screen.
    pub fn sync_validity(
        &mut self,
        current_screen: UiScreen,
        browser_changed: bool,
        extras_changed: bool,
    ) {
        if current_screen != UiScreen::ServerBrowser || browser_changed || extras_changed {
            self.valid = false;
        }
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
        etgold_mode: None,
        etgold_min: None,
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

pub(super) fn unsorted_visible_rows(
    browser: &ServerBrowserState,
    extras: &BrowserExtras,
) -> Vec<ServerEntry> {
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
                .filter(ServerEntry::is_supported_by_running_client)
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

pub(super) fn format_ago(since: Instant) -> String {
    let secs = since.elapsed().as_secs();
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m {:02}s ago", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m ago", secs / 3600, (secs / 60) % 60)
    }
}
