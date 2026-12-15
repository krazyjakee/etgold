//! Visible server rows: filtering, sorting and the per-frame row cache.

use super::*;
use crate::ui::state::{ServerSearchMeta, cmp_ascii_lowercase};

/// Minimum interval between visible-row cache rebuilds while a master/LAN refresh or ping sweep
/// is actively streaming replies (~10 Hz). User filter/sort/tab edits, structural removals, and
/// refresh completion bypass this throttle and rebuild immediately.
pub const ROW_CACHE_REFRESH_INTERVAL: Duration = Duration::from_millis(100);

/// Owned placeholder for an offline Favourite / Recent address without a live row in
/// [`ServerBrowserState::servers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceholderRow {
    pub(super) entry: ServerEntry,
    meta: ServerSearchMeta,
}

/// One row in [`BrowserRowCache`]: either a zero-copy index into
/// [`ServerBrowserState::servers`] or an owned placeholder for an offline Favourite / Recent
/// server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachedRow {
    /// Index into [`ServerBrowserState::servers`].
    Live(usize),
    /// Synthesized placeholder for an offline Favourite / Recent address.
    Placeholder(Box<PlaceholderRow>),
}

impl CachedRow {
    /// Resolves this cached row to a [`ServerEntry`] reference against `servers`.
    #[must_use]
    pub fn resolve<'a>(&'a self, servers: &'a [ServerEntry]) -> Option<&'a ServerEntry> {
        match self {
            Self::Live(idx) => servers.get(*idx),
            Self::Placeholder(row) => Some(&row.entry),
        }
    }
}

/// Cached filtered & sorted server row indices so we don't re-filter, re-sort, or clone every
/// `ServerEntry` on every frame, and so streaming refresh sweeps rebuild at most ~10 Hz.
#[derive(Default)]
pub struct BrowserRowCache {
    pub(super) rows: Vec<CachedRow>,
    pub(super) valid: bool,
    pub(super) force_rebuild: bool,
    pub(super) last_rebuild: Option<Instant>,
    pub(super) was_refreshing: bool,
    pub(super) structural_generation: u64,
    pub(super) min_servers_len: usize,
}

impl BrowserRowCache {
    /// Updates cache validity on every frame (including while `InGame` / `Connecting` /
    /// `MainMenu`) before any early return so Bevy's per-system change-detection tick never
    /// swallows updates to [`ServerBrowserState`] or [`BrowserExtras`] that happened off the
    /// Server Browser screen.
    pub fn sync_validity(
        &mut self,
        current_screen: UiScreen,
        browser_changed: bool,
        extras_changed: bool,
        refreshing: bool,
    ) {
        if current_screen != UiScreen::ServerBrowser {
            self.valid = false;
            self.force_rebuild = true;
            self.was_refreshing = refreshing;
            return;
        }
        if self.was_refreshing && !refreshing {
            // Refresh / ping sweep just completed: flush the final list immediately.
            self.valid = false;
            self.force_rebuild = true;
        } else if browser_changed || extras_changed {
            self.valid = false;
            if !refreshing {
                self.force_rebuild = true;
            }
        }
        self.was_refreshing = refreshing;
    }

    /// Marks the cache dirty for an immediate rebuild (bypassing the streaming-refresh throttle),
    /// e.g. after user filter, sort, tab, or favourite changes.
    pub fn mark_immediate_rebuild(&mut self) {
        self.valid = false;
        self.force_rebuild = true;
    }

    /// Returns `true` when the row cache should rebuild right now at `now`.
    #[must_use]
    pub fn should_rebuild(
        &self,
        now: Instant,
        refreshing: bool,
        structural_generation: u64,
        servers_len: usize,
    ) -> bool {
        if structural_generation != self.structural_generation || servers_len < self.min_servers_len
        {
            return true;
        }
        if self.valid {
            return false;
        }
        if self.force_rebuild || !refreshing {
            return true;
        }
        self.last_rebuild
            .is_none_or(|last| now.saturating_duration_since(last) >= ROW_CACHE_REFRESH_INTERVAL)
    }

    /// Rebuilds the cached row indices from `browser` and `extras`.
    pub fn rebuild(&mut self, browser: &ServerBrowserState, extras: &BrowserExtras, now: Instant) {
        self.rows = visible_cached_rows(browser, extras);
        self.min_servers_len = self
            .rows
            .iter()
            .filter_map(|row| match row {
                CachedRow::Live(idx) => Some(*idx + 1),
                CachedRow::Placeholder(_) => None,
            })
            .max()
            .unwrap_or(0);
        self.structural_generation = browser.structural_generation;
        self.last_rebuild = Some(now);
        self.valid = true;
        self.force_rebuild = false;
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
        punkbuster: false,
        compatibility: ModCompatibility::Compatible,
        etgold_mode: None,
        etgold_min: None,
    }
}

fn make_placeholder_row(addr: SocketAddr, name: Option<&str>) -> PlaceholderRow {
    let entry = placeholder_entry(addr, name);
    let meta = ServerSearchMeta::from_entry(&entry);
    PlaceholderRow { entry, meta }
}

fn sort_cached_rows(rows: &mut [CachedRow], browser: &ServerBrowserState, extras: &BrowserExtras) {
    if browser.sort_by == ServerSortColumn::GameType {
        let game_type = |row: &CachedRow| {
            row.resolve(&browser.servers)
                .and_then(|entry| extras.parsed_info(entry.address).gametype)
                .unwrap_or(i32::MAX)
        };
        if browser.sort_ascending {
            rows.sort_by_cached_key(game_type);
        } else {
            rows.sort_by_cached_key(|row| std::cmp::Reverse(game_type(row)));
        }
    } else {
        browser.sort_rows(rows, |browser, row| match row {
            CachedRow::Live(idx) => browser.live_row(*idx),
            CachedRow::Placeholder(p) => (&p.entry, Some(&p.meta)),
        });
    }
}

/// Cached row indices (plus placeholders for offline favourites/recents) shown for the active tab,
/// after every filter and the active sort.
#[must_use]
pub(super) fn visible_cached_rows(
    browser: &ServerBrowserState,
    extras: &BrowserExtras,
) -> Vec<CachedRow> {
    let client_ver = etgold_net::current_client_semver();
    let needle = browser.search_text.trim().to_ascii_lowercase();
    let has_meta = browser.search_meta_synced();
    let mut rows: Vec<CachedRow> = match extras.source {
        BrowserSource::Internet | BrowserSource::Lan => {
            let want_lan = extras.source == BrowserSource::Lan;
            let compiled = CompiledBrowserFilters::new(&extras.filters);
            let mut out = Vec::new();
            for (idx, srv) in browser.servers.iter().enumerate() {
                let src = extras.row_sources.get(&srv.address);
                let lan = src == Some(&ServerSource::Lan);
                let manual = src == Some(&ServerSource::Manual);
                if lan != want_lan || manual {
                    continue;
                }
                if !browser.passes_base_filters(idx, client_ver, &needle) {
                    continue;
                }
                let meta = has_meta.then(|| &browser.search_meta[idx]);
                let parsed = extras.parsed_info(srv.address);
                if compiled.passes(srv, meta, parsed) {
                    out.push(CachedRow::Live(idx));
                }
            }
            out
        }
        BrowserSource::Favourites | BrowserSource::Recent => {
            let addrs: Vec<SocketAddr> = if extras.source == BrowserSource::Favourites {
                let mut favs: Vec<SocketAddr> = browser.favorites.iter().copied().collect();
                favs.sort_by_cached_key(ToString::to_string);
                favs
            } else {
                extras.recent.iter().map(|(a, _)| *a).collect()
            };
            let mut out = Vec::with_capacity(addrs.len());
            for addr in addrs {
                if let Some(idx) = browser.get_server_index(addr) {
                    let srv = &browser.servers[idx];
                    if let Some(ver) = client_ver
                        && !srv.is_version_compatible(ver)
                    {
                        continue;
                    }
                    if !browser.matches_search(idx, &needle) {
                        continue;
                    }
                    out.push(CachedRow::Live(idx));
                } else {
                    let placeholder = make_placeholder_row(addr, extras.known_name(addr));
                    if let Some(ver) = client_ver
                        && !placeholder.entry.is_version_compatible(ver)
                    {
                        continue;
                    }
                    if !placeholder.meta.matches(&needle) {
                        continue;
                    }
                    out.push(CachedRow::Placeholder(Box::new(placeholder)));
                }
            }
            out
        }
    };
    sort_cached_rows(&mut rows, browser, extras);
    rows
}

/// Owned snapshot of rows shown for the active tab, after every filter and the active sort.
#[cfg(test)]
#[must_use]
pub fn visible_rows(browser: &ServerBrowserState, extras: &BrowserExtras) -> Vec<ServerEntry> {
    visible_cached_rows(browser, extras)
        .into_iter()
        .filter_map(|row| match row {
            CachedRow::Live(idx) => browser.servers.get(idx).cloned(),
            CachedRow::Placeholder(p) => Some(p.entry),
        })
        .collect()
}

/// Zero-allocation ASCII case-insensitive string comparator for sorting server info keys.
pub(super) fn cmp_ascii_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    cmp_ascii_lowercase(a, b).then_with(|| a.cmp(b))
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
