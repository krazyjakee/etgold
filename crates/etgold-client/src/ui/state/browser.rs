//! Server browser and download overlay view-models.

use std::collections::HashMap;

use etgold_net::{
    EtGoldServerMode, SemVer, current_client_semver, parse_etgold_server_info, satisfies_etgold_min,
};

use super::*;

/// Mod compatibility classification for a discovered server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModCompatibility {
    /// Supported stock `etmain` or `legacy` server.
    Compatible,
    /// Supported community mod (`etpro`, `jaymod`, `silent`, `nitmod`, `etjump`, `nq`) via
    /// ETGold's native Rust mod profile (servers enforcing closed-source binary checks such as
    /// ETPro `b_anticheat 1` may still refuse ETGold: the 32-bit native bridge cannot run mod
    /// binaries yet).
    CommunityMod {
        /// Server's reported `fs_game` / mod name.
        mod_name: String,
        /// Detected [`etgold_cgame::GameProfile`].
        profile: etgold_cgame::GameProfile,
        /// Informative tooltip shown in the server browser.
        note: String,
    },
    /// Unsupported unrecognized binary mod.
    Unsupported {
        /// Server's reported `fs_game` / mod name.
        mod_name: String,
        /// Plain-English explanation shown in tooltips and connection error dialogs.
        reason: String,
    },
}

impl ModCompatibility {
    /// Returns `true` if ETGold can join and play on this server mod.
    #[must_use]
    pub const fn is_compatible(&self) -> bool {
        matches!(self, Self::Compatible | Self::CommunityMod { .. })
    }

    /// Classifies a server's `fs_game` / `gamename` string into [`ModCompatibility`].
    #[must_use]
    pub fn classify(fs_game: &str) -> Self {
        let trimmed = fs_game.trim();
        let normalized = trimmed.to_ascii_lowercase();
        if normalized.is_empty() || normalized == "etmain" || normalized == "legacy" {
            Self::Compatible
        } else {
            let detected = etgold_cgame::GameProfile::detect(Some(trimmed), None);
            if detected.is_community_mod() {
                let caps = detected.capabilities();
                let note = if caps.may_require_native_bridge {
                    format!(
                        "{} server (supported via ETGold native mod profile; servers that enforce the mod's closed-source client checks may refuse the connection).",
                        caps.display_name
                    )
                } else {
                    format!(
                        "{} server (supported via ETGold native mod profile).",
                        caps.display_name
                    )
                };
                Self::CommunityMod {
                    mod_name: trimmed.to_owned(),
                    profile: detected,
                    note,
                }
            } else {
                Self::Unsupported {
                    mod_name: trimmed.to_owned(),
                    reason: format!(
                        "This server runs the '{trimmed}' mod, which is not yet supported by ETGold. Filter by 'Compatible' in the server browser to see playable servers."
                    ),
                }
            }
        }
    }
}

/// Active sort column in the Server Browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServerSortColumn {
    /// Sort by round-trip ping in milliseconds.
    #[default]
    Ping,
    /// Sort by active human player count.
    Players,
    /// Sort alphabetically by stripped server hostname.
    Name,
    /// Sort alphabetically by map name.
    Map,
    /// Sort by `g_gametype` (needs the `getinfo` reply, see `browser::sort_rows`).
    GameType,
    /// Sort alphabetically by mod directory (`fs_game`).
    Mod,
}

/// Single server row in [`ServerBrowserState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEntry {
    /// Server UDP address.
    pub address: SocketAddr,
    /// Raw server hostname (may contain Quake color codes).
    pub hostname: String,
    /// Current map name.
    pub map_name: String,
    /// Mod directory (`etmain`, `legacy`, `etpro`, `jaymod`, etc.).
    pub fs_game: String,
    /// Human player count.
    pub human_players: u32,
    /// Bot player count.
    pub bot_players: u32,
    /// Maximum client slots.
    pub max_players: u32,
    /// Measured ping in milliseconds.
    pub ping_ms: u32,
    /// Whether `sv_pure` is enabled.
    pub pure: bool,
    /// Whether the server requires a password.
    pub needs_password: bool,
    /// Whether the server advertises PunkBuster (`punkbuster` / `sv_punkbuster`).
    pub punkbuster: bool,
    /// Computed compatibility classification.
    pub compatibility: ModCompatibility,
    /// ETGold server operating mode (`etgold_mode`: `classic` | `native`), if advertised.
    pub etgold_mode: Option<EtGoldServerMode>,
    /// Minimum ETGold client version (`etgold_min`) required by the server, if advertised.
    pub etgold_min: Option<SemVer>,
}

impl ServerEntry {
    /// Builds a [`ServerEntry`] from a live [`etgold_net::ServerStatus`] OOB response.
    #[must_use]
    pub fn from_server_status(status: &ServerStatus) -> Self {
        let hostname = status
            .info
            .get("sv_hostname")
            .or_else(|| status.info.get("hostname"))
            .unwrap_or("Unnamed ET Server")
            .to_owned();
        let map_name = status.info.get("mapname").unwrap_or("unknown").to_owned();
        let fs_game = status
            .info
            .get("fs_game")
            .or_else(|| status.info.get("gamename"))
            .unwrap_or("etmain")
            .to_owned();
        let max_players = status
            .info
            .get("sv_maxclients")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(24);
        let pure = status.info.get("sv_pure").is_some_and(|v| v.trim() != "0");
        let needs_password = status
            .info
            .get("g_needpass")
            .is_some_and(|v| v.trim() != "0");

        let mut humans = 0u32;
        let mut bots = 0u32;
        for player in &status.players {
            if player.ping == 0 {
                bots += 1;
            } else {
                humans += 1;
            }
        }

        let compatibility = ModCompatibility::classify(&fs_game);
        let (parsed_mode, parsed_min) = parse_etgold_server_info(&status.info);
        let punkbuster = status.punkbuster || etgold_net::parse_punkbuster_flag(&status.info);
        Self {
            address: status.address,
            hostname,
            map_name,
            fs_game,
            human_players: humans,
            bot_players: bots,
            max_players,
            ping_ms: status.ping_ms,
            pure,
            needs_password,
            punkbuster,
            compatibility,
            etgold_mode: status.etgold_mode.or(parsed_mode),
            etgold_min: status.etgold_min.or(parsed_min),
        }
    }

    /// Builds a [`ServerEntry`] from a browser `infoResponse` (`hostname`, `mapname`, `clients`,
    /// `humans`, `sv_maxclients`, `game`/`gamename`, `needpass`, `pure`, `etgold_mode`,
    /// `etgold_min`).
    #[must_use]
    pub fn from_info(address: SocketAddr, info: &InfoString, ping_ms: u32) -> Self {
        let num = |key: &str| info.get(key).and_then(|v| v.trim().parse::<u32>().ok());
        let flag = |key: &str| {
            info.get(key)
                .is_some_and(|v| v.trim() != "0" && !v.trim().is_empty())
        };
        let fs_game = info
            .get("game")
            .or_else(|| info.get("fs_game"))
            .filter(|g| !g.trim().is_empty())
            .unwrap_or("etmain")
            .to_owned();
        let clients = num("clients").unwrap_or(0);
        let humans = num("humans").unwrap_or(clients).min(clients);
        let compatibility = ModCompatibility::classify(&fs_game);
        let (etgold_mode, etgold_min) = parse_etgold_server_info(info);
        let punkbuster = etgold_net::parse_punkbuster_flag(info);
        Self {
            address,
            hostname: info
                .get("hostname")
                .or_else(|| info.get("sv_hostname"))
                .unwrap_or("Unnamed ET Server")
                .to_owned(),
            map_name: info.get("mapname").unwrap_or("unknown").to_owned(),
            fs_game,
            human_players: humans,
            bot_players: clients - humans,
            max_players: num("sv_maxclients").unwrap_or(0),
            ping_ms,
            pure: flag("pure"),
            needs_password: flag("needpass") || flag("g_needpass"),
            punkbuster,
            compatibility,
            etgold_mode,
            etgold_min,
        }
    }

    /// Total occupied slots (humans + bots).
    #[must_use]
    pub const fn total_players(&self) -> u32 {
        self.human_players + self.bot_players
    }

    /// Returns `true` when `client_ver` satisfies this server's `etgold_min` requirement
    /// (always `true` for stock servers without `etgold_min`).
    #[must_use]
    pub const fn is_version_compatible(&self, client_ver: SemVer) -> bool {
        satisfies_etgold_min(client_ver, self.etgold_min)
    }

    /// Returns `true` when the running ETGold client satisfies this server's `etgold_min`.
    #[must_use]
    pub fn is_supported_by_running_client(&self) -> bool {
        current_client_semver().is_none_or(|ver| self.is_version_compatible(ver))
    }
}

/// Precomputed color-stripped, ASCII-lowercased fields for a [`ServerEntry`] so filtering and
/// sorting avoid repeated `strip_colors` / `to_ascii_lowercase` allocations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSearchMeta {
    /// `strip_colors(&entry.hostname).to_ascii_lowercase()`.
    pub hostname_lower: String,
    /// `entry.map_name.to_ascii_lowercase()`.
    pub map_lower: String,
    /// `entry.fs_game.to_ascii_lowercase()`.
    pub mod_lower: String,
}

impl ServerSearchMeta {
    /// Computes normalized search/sort strings for `entry`.
    #[must_use]
    pub fn from_entry(entry: &ServerEntry) -> Self {
        Self {
            hostname_lower: strip_colors(&entry.hostname).to_ascii_lowercase(),
            map_lower: entry.map_name.to_ascii_lowercase(),
            mod_lower: entry.fs_game.to_ascii_lowercase(),
        }
    }
}

fn cmp_ascii_lowercase(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
}

/// Decoupled Server Browser filter, sort, favorites, and server list state.
#[derive(Resource, Debug, Clone)]
pub struct ServerBrowserState {
    /// Discovered servers.
    pub servers: Vec<ServerEntry>,
    /// `SocketAddr` -> index into [`Self::servers`], maintained by [`Self::upsert_server`],
    /// [`Self::remove_server`], [`Self::retain_servers`], and [`Self::clear_servers`].
    pub(crate) server_index: HashMap<SocketAddr, usize>,
    /// Parallel to [`Self::servers`]: precomputed color-stripped, ASCII-lowercased hostname,
    /// map, and mod strings populated on insert/update.
    pub(crate) search_meta: Vec<ServerSearchMeta>,
    /// Monotonic counter bumped whenever entries are removed or reordered in [`Self::servers`]
    /// so cached row indices rebuild immediately.
    pub(crate) structural_generation: u64,
    /// Whether a master/LAN refresh or ping sweep is actively running.
    pub(crate) refreshing: bool,
    /// Show only compatible (`etmain` / `legacy` / supported community mod) servers.
    pub filter_compatible_only: bool,
    /// Hide servers that require PunkBuster (`sv_punkbuster 1`).
    pub filter_hide_punkbuster: bool,
    /// Hide empty servers (0 total players).
    pub filter_non_empty: bool,
    /// Hide completely full servers.
    pub filter_not_full: bool,
    /// Show only favorited servers.
    pub filter_favorites_only: bool,
    /// Maximum acceptable ping in milliseconds (`0` = unlimited).
    pub max_ping_ms: u32,
    /// Free-text search filter across server name, map, and mod.
    pub search_text: String,
    /// Current sort column.
    pub sort_by: ServerSortColumn,
    /// Sort direction (`true` = ascending, `false` = descending).
    pub sort_ascending: bool,
    /// Currently highlighted server row.
    pub selected: Option<SocketAddr>,
    /// User-bookmarked favorite server addresses.
    pub favorites: HashSet<SocketAddr>,
    /// Direct Connect `host:port` input string.
    pub direct_connect_addr: String,
    /// Optional Direct Connect password (sent as `et://host:port/password`).
    pub direct_connect_password: String,
    /// `getstatus` player list (`name`, `score`, `ping`) of the selected server, if received.
    pub selected_players: Vec<StatusPlayer>,
    /// Whether the LAN tab is active (Refresh runs LAN discovery instead of the masters).
    pub lan_mode: bool,
    /// Optional status banner (e.g. `"Querying master.etlegacy.com..."`).
    pub status_message: String,
}

impl Default for ServerBrowserState {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            server_index: HashMap::new(),
            search_meta: Vec::new(),
            structural_generation: 0,
            refreshing: false,
            filter_compatible_only: true,
            filter_hide_punkbuster: false,
            filter_non_empty: false,
            filter_not_full: false,
            filter_favorites_only: false,
            max_ping_ms: 250,
            search_text: String::new(),
            sort_by: ServerSortColumn::Ping,
            sort_ascending: true,
            selected: None,
            favorites: HashSet::new(),
            direct_connect_addr: "127.0.0.1:27960".to_owned(),
            direct_connect_password: String::new(),
            selected_players: Vec::new(),
            lan_mode: false,
            status_message: "Click Refresh to query Protocol 84 / ET:Legacy master servers."
                .to_owned(),
        }
    }
}

impl ServerBrowserState {
    /// Rebuilds [`Self::server_index`] and [`Self::search_meta`] from [`Self::servers`].
    pub fn rebuild_index(&mut self) {
        self.server_index.clear();
        self.search_meta.clear();
        self.server_index.reserve(self.servers.len());
        self.search_meta.reserve(self.servers.len());
        for (idx, srv) in self.servers.iter().enumerate() {
            self.search_meta.push(ServerSearchMeta::from_entry(srv));
            self.server_index.entry(srv.address).or_insert(idx);
        }
    }

    /// Returns the index of `addr` in [`Self::servers`] in O(1) when indexed, falling back to
    /// a linear scan if [`Self::servers`] was mutated directly.
    #[must_use]
    pub fn get_server_index(&self, addr: SocketAddr) -> Option<usize> {
        if let Some(&idx) = self.server_index.get(&addr)
            && self.servers.get(idx).is_some_and(|s| s.address == addr)
        {
            return Some(idx);
        }
        if self.server_index.len() != self.servers.len() {
            return self.servers.iter().position(|s| s.address == addr);
        }
        None
    }

    /// Returns the server row for `addr`, if present.
    #[must_use]
    pub fn get_server(&self, addr: SocketAddr) -> Option<&ServerEntry> {
        self.get_server_index(addr)
            .and_then(|idx| self.servers.get(idx))
    }

    /// Returns a mutable reference to the server row for `addr`, if present.
    ///
    /// Callers modifying `hostname`, `map_name`, or `fs_game` should use [`Self::upsert_server`]
    /// so [`Self::search_meta`] stays synchronized.
    pub fn get_server_mut(&mut self, addr: SocketAddr) -> Option<&mut ServerEntry> {
        if self.server_index.len() != self.servers.len() {
            self.rebuild_index();
        }
        let &idx = self.server_index.get(&addr)?;
        self.servers.get_mut(idx)
    }

    /// Inserts or updates a server row in O(1) and refreshes its precomputed search/sort keys.
    pub fn upsert_server(&mut self, entry: ServerEntry) {
        if self.server_index.len() != self.servers.len()
            || self.search_meta.len() != self.servers.len()
        {
            self.rebuild_index();
        }
        let meta = ServerSearchMeta::from_entry(&entry);
        let addr = entry.address;
        if let Some(&idx) = self.server_index.get(&addr) {
            self.servers[idx] = entry;
            self.search_meta[idx] = meta;
        } else {
            let idx = self.servers.len();
            self.servers.push(entry);
            self.search_meta.push(meta);
            self.server_index.insert(addr, idx);
        }
    }

    /// Removes the server row for `addr` in O(1) via swap-remove, keeping the address index
    /// and precomputed search metadata in sync.
    pub fn remove_server(&mut self, addr: SocketAddr) -> bool {
        if self.server_index.len() != self.servers.len()
            || self.search_meta.len() != self.servers.len()
        {
            self.rebuild_index();
        }
        let Some(idx) = self.server_index.remove(&addr) else {
            return false;
        };
        self.servers.swap_remove(idx);
        self.search_meta.swap_remove(idx);
        if let Some(moved) = self.servers.get(idx) {
            self.server_index.insert(moved.address, idx);
        }
        self.structural_generation = self.structural_generation.wrapping_add(1);
        true
    }

    /// Retains only server rows matching `keep`, keeping the address index and search metadata
    /// synchronized.
    pub fn retain_servers(&mut self, mut keep: impl FnMut(&ServerEntry) -> bool) {
        if self.server_index.len() != self.servers.len()
            || self.search_meta.len() != self.servers.len()
        {
            self.rebuild_index();
        }
        let orig_len = self.servers.len();
        let mut write = 0;
        for read in 0..orig_len {
            if keep(&self.servers[read]) {
                if write != read {
                    self.servers.swap(write, read);
                    self.search_meta.swap(write, read);
                }
                write += 1;
            }
        }
        if write == orig_len {
            return;
        }
        self.servers.truncate(write);
        self.search_meta.truncate(write);
        self.server_index.clear();
        for (idx, srv) in self.servers.iter().enumerate() {
            self.server_index.insert(srv.address, idx);
        }
        self.structural_generation = self.structural_generation.wrapping_add(1);
    }

    /// Clears all server rows along with their address index and search metadata.
    pub fn clear_servers(&mut self) {
        if self.servers.is_empty() && self.server_index.is_empty() && self.search_meta.is_empty() {
            return;
        }
        self.servers.clear();
        self.search_meta.clear();
        self.server_index.clear();
        self.structural_generation = self.structural_generation.wrapping_add(1);
    }

    /// Returns whether [`Self::search_meta`] is synchronized with [`Self::servers`].
    #[must_use]
    pub(crate) fn search_meta_synced(&self) -> bool {
        self.search_meta.len() == self.servers.len()
    }

    /// Whether `self.servers[idx]` passes all base [`ServerBrowserState`] filters.
    /// `needle` must already be trimmed and ASCII-lowercased.
    #[must_use]
    pub(crate) fn passes_base_filters(
        &self,
        idx: usize,
        client_ver: Option<SemVer>,
        needle: &str,
    ) -> bool {
        let srv = &self.servers[idx];
        if let Some(ver) = client_ver
            && !srv.is_version_compatible(ver)
        {
            return false;
        }
        if self.filter_compatible_only && !srv.compatibility.is_compatible() {
            return false;
        }
        if self.filter_hide_punkbuster && srv.punkbuster {
            return false;
        }
        if self.filter_non_empty && srv.total_players() == 0 {
            return false;
        }
        if self.filter_not_full && srv.total_players() >= srv.max_players {
            return false;
        }
        if self.filter_favorites_only && !self.favorites.contains(&srv.address) {
            return false;
        }
        if self.max_ping_ms > 0 && srv.ping_ms > self.max_ping_ms {
            return false;
        }
        if !needle.is_empty() {
            if self.search_meta.len() == self.servers.len() {
                let meta = &self.search_meta[idx];
                if !meta.hostname_lower.contains(needle)
                    && !meta.map_lower.contains(needle)
                    && !meta.mod_lower.contains(needle)
                {
                    return false;
                }
            } else {
                let clean_name = strip_colors(&srv.hostname).to_ascii_lowercase();
                let map = srv.map_name.to_ascii_lowercase();
                let fs_game = srv.fs_game.to_ascii_lowercase();
                if !clean_name.contains(needle)
                    && !map.contains(needle)
                    && !fs_game.contains(needle)
                {
                    return false;
                }
            }
        }
        true
    }

    /// Toggles favorite status for `address` and returns the new favorite state.
    pub fn toggle_favorite(&mut self, address: SocketAddr) -> bool {
        if self.favorites.remove(&address) {
            false
        } else {
            self.favorites.insert(address);
            true
        }
    }

    /// Returns `true` if `address` is marked as a favorite.
    #[must_use]
    pub fn is_favorite(&self, address: SocketAddr) -> bool {
        self.favorites.contains(&address)
    }

    /// Cycles or switches the active sort column.
    pub fn set_sort(&mut self, column: ServerSortColumn) {
        if self.sort_by == column {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort_by = column;
            self.sort_ascending = !matches!(column, ServerSortColumn::Players);
        }
    }

    /// Returns references to servers passing all active filters (including the running client's
    /// `etgold_min` compatibility check), ordered by the active sort rule.
    #[must_use]
    pub fn filtered_and_sorted(&self) -> Vec<&ServerEntry> {
        self.filtered_and_sorted_for_version(current_client_semver())
    }

    /// Returns references to servers passing all active filters for `client_ver` (hiding any
    /// server whose `etgold_min` is strictly newer than `client_ver`), ordered by the active sort
    /// rule.
    #[must_use]
    pub fn filtered_and_sorted_for_version(&self, client_ver: Option<SemVer>) -> Vec<&ServerEntry> {
        let needle = self.search_text.trim().to_ascii_lowercase();
        let mut indices: Vec<usize> = (0..self.servers.len())
            .filter(|&idx| self.passes_base_filters(idx, client_ver, &needle))
            .collect();

        let order = |ord: std::cmp::Ordering| {
            if self.sort_ascending {
                ord
            } else {
                ord.reverse()
            }
        };
        let has_meta = self.search_meta_synced();
        match self.sort_by {
            ServerSortColumn::Ping => {
                indices
                    .sort_by(|&a, &b| order(self.servers[a].ping_ms.cmp(&self.servers[b].ping_ms)));
            }
            ServerSortColumn::Players => {
                indices.sort_by(|&a, &b| {
                    let sa = &self.servers[a];
                    let sb = &self.servers[b];
                    order(
                        sa.human_players
                            .cmp(&sb.human_players)
                            .then_with(|| sa.total_players().cmp(&sb.total_players())),
                    )
                });
            }
            ServerSortColumn::Name => {
                if has_meta {
                    indices.sort_by(|&a, &b| {
                        order(
                            self.search_meta[a]
                                .hostname_lower
                                .cmp(&self.search_meta[b].hostname_lower),
                        )
                    });
                } else {
                    indices.sort_by_cached_key(|&i| {
                        strip_colors(&self.servers[i].hostname).to_ascii_lowercase()
                    });
                    if !self.sort_ascending {
                        indices.reverse();
                    }
                }
            }
            ServerSortColumn::Map => {
                if has_meta {
                    indices.sort_by(|&a, &b| {
                        order(
                            self.search_meta[a]
                                .map_lower
                                .cmp(&self.search_meta[b].map_lower),
                        )
                    });
                } else {
                    indices.sort_by(|&a, &b| {
                        order(cmp_ascii_lowercase(
                            &self.servers[a].map_name,
                            &self.servers[b].map_name,
                        ))
                    });
                }
            }
            ServerSortColumn::Mod => {
                if has_meta {
                    indices.sort_by(|&a, &b| {
                        order(
                            self.search_meta[a]
                                .mod_lower
                                .cmp(&self.search_meta[b].mod_lower),
                        )
                    });
                } else {
                    indices.sort_by(|&a, &b| {
                        order(cmp_ascii_lowercase(
                            &self.servers[a].fs_game,
                            &self.servers[b].fs_game,
                        ))
                    });
                }
            }
            // The gametype lives in the per-server `getinfo` reply held by the browser extras.
            ServerSortColumn::GameType => {}
        }
        indices.into_iter().map(|i| &self.servers[i]).collect()
    }
}

/// Decoupled `.pk3` autodownload progress modal state.
#[derive(Resource, Debug, Clone)]
pub struct DownloadOverlayState {
    /// Whether a download is currently active.
    pub active: bool,
    /// Target `.pk3` relative path (e.g. `"etmain/supplydepot2.pk3"`).
    pub file_name: String,
    /// Bytes received so far.
    pub bytes_received: u64,
    /// Total expected bytes, if reported by HTTP `Content-Length`.
    pub total_bytes: Option<u64>,
    /// Current transfer throughput in bytes per second.
    pub speed_bytes_per_sec: f64,
    /// Transport protocol label (`"HTTP"` or `"UDP"`).
    pub transport_label: String,
    /// Optional error message if the download failed.
    pub error_message: Option<String>,
    /// Set to `true` when the user clicks Cancel.
    pub cancel_requested: bool,
}

impl Default for DownloadOverlayState {
    fn default() -> Self {
        Self {
            active: false,
            file_name: String::new(),
            bytes_received: 0,
            total_bytes: None,
            speed_bytes_per_sec: 0.0,
            transport_label: "HTTP".to_owned(),
            error_message: None,
            cancel_requested: false,
        }
    }
}

impl DownloadOverlayState {
    /// Updates modal fields from an [`etgold_vfs::DownloadProgress`] snapshot.
    pub fn update_from_progress(&mut self, progress: &DownloadProgress, speed_bytes_per_sec: f64) {
        self.active = true;
        self.file_name.clone_from(&progress.file);
        self.bytes_received = progress.bytes_received;
        self.total_bytes = progress.total_bytes;
        self.speed_bytes_per_sec = speed_bytes_per_sec.max(0.0);
        self.error_message = None;
    }

    /// Completion fraction in `0.0..=1.0`, or `None` if total size is unknown.
    #[must_use]
    pub fn progress_fraction(&self) -> Option<f32> {
        let total = self.total_bytes?;
        if total == 0 {
            return Some(1.0);
        }
        Some((self.bytes_received as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }

    /// Estimated remaining time in seconds, if total size and speed are known.
    #[must_use]
    pub fn eta_secs(&self) -> Option<f64> {
        let total = self.total_bytes?;
        if self.speed_bytes_per_sec <= 1.0 || self.bytes_received >= total {
            return None;
        }
        Some((total - self.bytes_received) as f64 / self.speed_bytes_per_sec)
    }
}
