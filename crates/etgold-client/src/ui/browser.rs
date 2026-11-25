//! Main Menu, Server Browser, and `.pk3` Autodownload Progress Modal (Issue #18), with the
//! Internet / LAN / Favourites / Recent tabs, per-profile favourites and recents, the server
//! details pane and the ET:Legacy browser filters (#87).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Instant;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{InfoString, strip_colors};
use etgold_net::{ConnectionState, NetClient, ServerSource, StatusPlayer};

use crate::bridge::ClientGameSession;
use crate::bridge::master::BrowserPingRequest;
use crate::config::ConfigState;
use crate::profile;
use crate::ui::connection::{ConnectionDialog, ConnectionUiState, connect_target};
use crate::ui::state::{
    CvarStore, DownloadOverlayState, ModCompatibility, ServerBrowserActionEvent,
    ServerBrowserState, ServerEntry, ServerSortColumn, UiOverlays, UiScreen,
};
use crate::ui::theme::{egui_colors, label_quake_colored};

/// Renders the Main Menu, Server Browser, and Download Progress modal according to [`UiScreen`].
#[allow(clippy::too_many_arguments)]
pub fn render_main_menu_and_browser_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut overlays: ResMut<UiOverlays>,
    mut browser: ResMut<ServerBrowserState>,
    mut download: ResMut<DownloadOverlayState>,
    mut browser_actions: MessageWriter<ServerBrowserActionEvent>,
    mut app_exit: MessageWriter<AppExit>,
    mut connection: ResMut<ConnectionUiState>,
    mut extras: ResMut<BrowserExtras>,
    mut pings: MessageWriter<BrowserPingRequest>,
    mut console_cmds: MessageWriter<crate::input::ConsoleCommandEvent>,
) {
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    match *screen.get() {
        UiScreen::MainMenu => {
            render_main_menu(
                ctx,
                &mut next_screen,
                &mut overlays,
                &mut app_exit,
                &mut console_cmds,
            );
        }
        UiScreen::ServerBrowser => {
            render_server_browser(
                ctx,
                &mut next_screen,
                &mut browser,
                &mut extras,
                &mut browser_actions,
                &mut pings,
                &mut connection,
            );
        }
        UiScreen::Downloading => {
            render_download_modal(ctx, &mut next_screen, &mut download, &mut browser_actions);
        }
        UiScreen::Connecting => {}
        UiScreen::FirstLaunchWizard | UiScreen::InGame => {
            if download.active {
                render_download_modal(ctx, &mut next_screen, &mut download, &mut browser_actions);
            }
        }
    }
}

fn render_main_menu(
    ctx: &egui::Context,
    next_screen: &mut NextState<UiScreen>,
    overlays: &mut UiOverlays,
    app_exit: &mut MessageWriter<AppExit>,
    console_cmds: &mut MessageWriter<crate::input::ConsoleCommandEvent>,
) {
    egui::Window::new("ETGOLD — WOLFENSTEIN: ENEMY TERRITORY")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .default_size([440.0, 390.0])
        .show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("ETGOLD")
                        .size(32.0)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.label(
                    egui::RichText::new("WOLFENSTEIN: ENEMY TERRITORY — PROTOCOL 84 CLIENT")
                        .size(11.5)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.add_space(16.0);

                let btn_size = egui::vec2(300.0, 36.0);
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(crate::i18n::tr("PLAY ONLINE — SERVER BROWSER"))
                                .strong()
                                .color(egui_colors::BG_DARK),
                        )
                        .fill(egui_colors::ACCENT_GOLD)
                        .min_size(btn_size),
                    )
                    .clicked()
                {
                    next_screen.set(UiScreen::ServerBrowser);
                }

                ui.add_space(6.0);
                if ui
                    .add(
                        egui::Button::new(crate::i18n::tr("LOCAL MAP EXPLORER (IN-GAME)"))
                            .min_size(btn_size),
                    )
                    .clicked()
                {
                    next_screen.set(UiScreen::InGame);
                }

                ui.add_space(6.0);
                if ui
                    .add(egui::Button::new(crate::i18n::tr("DEMOS")).min_size(btn_size))
                    .clicked()
                {
                    console_cmds.write(crate::input::ConsoleCommandEvent("demobrowser".to_owned()));
                }

                ui.add_space(6.0);
                if ui
                    .add(
                        egui::Button::new(crate::i18n::tr("SETTINGS & ETCONFIG.CFG IMPORT"))
                            .min_size(btn_size),
                    )
                    .clicked()
                {
                    overlays.show_settings = true;
                }

                ui.add_space(6.0);
                if ui
                    .add(
                        egui::Button::new(crate::i18n::tr("GAME DATA FOLDER WIZARD"))
                            .min_size(btn_size),
                    )
                    .clicked()
                {
                    next_screen.set(UiScreen::FirstLaunchWizard);
                }

                ui.add_space(6.0);
                if ui
                    .add(
                        egui::Button::new(crate::i18n::tr("DROP-DOWN CONSOLE (~)"))
                            .min_size(btn_size),
                    )
                    .clicked()
                {
                    overlays.show_console = !overlays.show_console;
                }

                ui.add_space(12.0);
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(crate::i18n::tr("QUIT TO DESKTOP"))
                                .color(egui_colors::TEXT_PARCHMENT),
                        )
                        .fill(egui_colors::ACCENT_CRIMSON)
                        .min_size(btn_size),
                    )
                    .clicked()
                {
                    app_exit.write(AppExit::Success);
                }
            });
        });
}

// ---------------------------------------------------------------------------------------------
// Server browser (#87): source tabs, persisted favourites / recents, details pane, ET:Legacy
// filters (`ui_netSource`, `ui_joinGameType`, `ui_browserShow*` from `src/ui/ui_main.c`).
// ---------------------------------------------------------------------------------------------

/// Per-profile recent servers file (next to [`crate::profile::FAVOURITES_FILE`]).
pub const RECENT_FILE: &str = "recentservers.dat";
/// Number of recent servers kept.
pub const MAX_RECENT: usize = 32;
/// Default server port used when an address is typed without one.
pub const DEFAULT_SERVER_PORT: u16 = 27960;

/// Server browser source tab (`ui_netSource`: `AS_LOCAL`, `AS_GLOBAL`, `AS_FAVORITES`, recent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowserSource {
    /// Master server list.
    #[default]
    Internet,
    /// LAN broadcast discovery.
    Lan,
    /// Bookmarked servers.
    Favourites,
    /// Recently joined servers.
    Recent,
}

impl BrowserSource {
    /// Tab label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Internet => "Internet",
            Self::Lan => "LAN",
            Self::Favourites => "Favourites",
            Self::Recent => "Recent",
        }
    }
}

/// ET:Legacy tri-state browser filter (`0` = any, `1` = only with, `2` = only without).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TriFilter {
    /// Do not filter.
    #[default]
    Any,
    /// Show only servers where the setting is on.
    With,
    /// Show only servers where the setting is off.
    Without,
}

impl TriFilter {
    /// Whether a server whose setting is `flag` passes.
    #[must_use]
    pub const fn passes(self, flag: bool) -> bool {
        match self {
            Self::Any => true,
            Self::With => flag,
            Self::Without => !flag,
        }
    }

    /// Next state when the filter button is clicked.
    #[must_use]
    pub const fn cycle(self) -> Self {
        match self {
            Self::Any => Self::With,
            Self::With => Self::Without,
            Self::Without => Self::Any,
        }
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Any => ": any",
            Self::With => ": yes",
            Self::Without => ": no",
        }
    }
}

/// ET gametypes (`gametype_t`), index = `g_gametype` value.
pub const GAMETYPES: &[(&str, &str)] = &[
    ("Single Player", "SP"),
    ("Cooperative", "COOP"),
    ("Objective", "OBJ"),
    ("Stopwatch", "SW"),
    ("Campaign", "CMP"),
    ("Last Man Standing", "LMS"),
    ("Map Voting", "MV"),
];

/// Short gametype column label for a `gametype` info value.
#[must_use]
pub fn gametype_short(gametype: Option<i32>) -> &'static str {
    gametype
        .and_then(|g| usize::try_from(g).ok())
        .and_then(|g| GAMETYPES.get(g))
        .map_or("?", |(_, short)| *short)
}

/// Extra ET:Legacy browser filters applied on top of [`ServerBrowserState`]'s base filters.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrowserFilters {
    /// `ui_joinGameType` (`None` = all).
    pub gametype: Option<i32>,
    /// `ui_browserShowHumans`: `With` hides servers with no humans (bot-filled / empty).
    pub humans: TriFilter,
    /// `ui_browserShowPasswordProtected`.
    pub password: TriFilter,
    /// `ui_browserShowFriendlyFire`.
    pub friendly_fire: TriFilter,
    /// `ui_browserShowAntilag`.
    pub antilag: TriFilter,
    /// `ui_browserShowMaxlives`.
    pub maxlives: TriFilter,
    /// `ui_browserShowWeaponsRestricted` (`weaprestrict != 100`).
    pub weapons_restricted: TriFilter,
    /// `ui_browserShowTeamBalanced`.
    pub balanced_teams: TriFilter,
    /// Comma-separated map substrings; a server must match one (empty = all).
    pub map_include: String,
    /// Comma-separated map substrings; matching servers are hidden.
    pub map_exclude: String,
    /// Comma-separated server-name substrings; a server must match one (empty = all).
    pub name_include: String,
    /// Comma-separated server-name substrings; matching servers are hidden.
    pub name_exclude: String,
}

fn info_flag(info: Option<&InfoString>, key: &str) -> bool {
    info.and_then(|i| i.get(key))
        .and_then(|v| v.trim().parse::<i32>().ok())
        .is_some_and(|v| v != 0)
}

fn split_terms(list: &str) -> impl Iterator<Item = String> + '_ {
    list.split(',')
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
}

fn matches_include_exclude(value: &str, include: &str, exclude: &str) -> bool {
    let value = value.to_ascii_lowercase();
    let mut includes = split_terms(include).peekable();
    if includes.peek().is_some() && !includes.any(|t| value.contains(&t)) {
        return false;
    }
    !split_terms(exclude).any(|t| value.contains(&t))
}

impl BrowserFilters {
    /// Whether `entry` (with its `getinfo` reply `info`, if any) passes every filter.
    #[must_use]
    pub fn passes(&self, entry: &ServerEntry, info: Option<&InfoString>) -> bool {
        if let Some(gt) = self.gametype {
            let server_gt = info
                .and_then(|i| i.get("gametype"))
                .and_then(|v| v.trim().parse::<i32>().ok());
            if server_gt != Some(gt) {
                return false;
            }
        }
        let weaprestrict = info
            .and_then(|i| i.get("weaprestrict"))
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(100);
        self.humans.passes(entry.human_players > 0)
            && self.password.passes(entry.needs_password)
            && self.friendly_fire.passes(info_flag(info, "friendlyFire"))
            && self.antilag.passes(info_flag(info, "g_antilag"))
            && self.maxlives.passes(info_flag(info, "maxlives"))
            && self.weapons_restricted.passes(weaprestrict != 100)
            && self.balanced_teams.passes(info_flag(info, "balancedteams"))
            && matches_include_exclude(&entry.map_name, &self.map_include, &self.map_exclude)
            && matches_include_exclude(
                &strip_colors(&entry.hostname),
                &self.name_include,
                &self.name_exclude,
            )
    }
}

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
    persisted: Option<PersistedLists>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PersistedLists {
    favourites_path: PathBuf,
    recent_path: PathBuf,
    favourites: Vec<(SocketAddr, String)>,
    recent: Vec<(SocketAddr, String)>,
}

impl BrowserExtras {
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

/// Bevy plugin for the extended server browser (#87).
pub struct BrowserUiPlugin;

impl Plugin for BrowserUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<BrowserExtras>()
            .add_message::<BrowserPingRequest>()
            .add_systems(
                Update,
                (
                    crate::bridge::master::handle_browser_ping_requests_system,
                    track_recent_server_system,
                    persist_browser_lists_system,
                )
                    .chain(),
            );
    }
}

fn read_list(path: &Path) -> Vec<(SocketAddr, String)> {
    std::fs::read_to_string(path)
        .map(|t| parse_server_list(&t))
        .unwrap_or_default()
}

fn write_list(path: &Path, entries: &[(SocketAddr, String)]) {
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

/// `Update`: loads the active profile's favourites / recents once the configs have run, and
/// writes them back whenever they change.
pub fn persist_browser_lists_system(
    cvars: Res<CvarStore>,
    config: Option<Res<ConfigState>>,
    mut browser: ResMut<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
) {
    if !config.is_some_and(|c| c.is_loaded()) {
        return;
    }
    let (Some(favourites_path), Some(recent_path)) = (
        profile::active_profile_file(&cvars.0, profile::FAVOURITES_FILE),
        profile::active_profile_file(&cvars.0, RECENT_FILE),
    ) else {
        return;
    };

    let stale = extras
        .persisted
        .as_ref()
        .is_none_or(|p| p.favourites_path != favourites_path || p.recent_path != recent_path);
    if stale {
        let favourites = read_list(&favourites_path);
        let recent = read_list(&recent_path);
        browser.favorites = favourites.iter().map(|(a, _)| *a).collect();
        extras.favourite_names = favourites
            .iter()
            .filter(|(_, n)| !n.is_empty())
            .cloned()
            .collect();
        extras.recent = recent;
        let favourites = extras.favourites_snapshot(&browser);
        let recent = extras.recent.clone();
        extras.persisted = Some(PersistedLists {
            favourites_path,
            recent_path,
            favourites,
            recent,
        });
        return;
    }

    if !browser.is_changed() && !extras.is_changed() {
        return;
    }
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

/// `Update`: records the server the client finished joining in the recent list.
pub fn track_recent_server_system(
    session: Option<Res<ClientGameSession>>,
    browser: Res<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    mut last: Local<Option<SocketAddr>>,
) {
    let active = session.as_deref().and_then(|s| {
        s.net
            .as_ref()
            .filter(|n| n.state() == ConnectionState::Active)
            .and_then(NetClient::server_addr)
            .map(|addr| (addr, s.cgame.state.match_info.hostname.clone()))
    });
    match active {
        Some((addr, hostname)) if *last != Some(addr) => {
            *last = Some(addr);
            let name = if hostname.is_empty() {
                browser
                    .servers
                    .iter()
                    .find(|s| s.address == addr)
                    .map(|s| s.hostname.clone())
                    .unwrap_or_default()
            } else {
                hostname
            };
            push_recent(&mut extras.recent, addr, &name);
        }
        Some(_) => {}
        None => *last = None,
    }
}

fn placeholder_entry(addr: SocketAddr, name: Option<&str>) -> ServerEntry {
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

/// Rows shown for the active tab, after every filter and the active sort.
#[must_use]
pub fn visible_rows(browser: &ServerBrowserState, extras: &BrowserExtras) -> Vec<ServerEntry> {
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
            let needle = browser.search_text.trim().to_ascii_lowercase();
            addrs
                .into_iter()
                .map(|addr| {
                    browser
                        .servers
                        .iter()
                        .find(|s| s.address == addr)
                        .cloned()
                        .unwrap_or_else(|| placeholder_entry(addr, extras.known_name(addr)))
                })
                .filter(|s| {
                    needle.is_empty()
                        || strip_colors(&s.hostname)
                            .to_ascii_lowercase()
                            .contains(&needle)
                        || s.map_name.to_ascii_lowercase().contains(&needle)
                })
                .collect()
        }
    }
}

fn format_ago(since: Instant) -> String {
    let secs = since.elapsed().as_secs();
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m {:02}s ago", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m ago", secs / 3600, (secs / 60) % 60)
    }
}

/// Player list + serverinfo key/values, shared by the browser details pane and the in-game
/// server info window (#88).
pub fn render_server_details(
    ui: &mut egui::Ui,
    id: &str,
    players: &[StatusPlayer],
    info: Option<&InfoString>,
) {
    ui.columns(2, |cols| {
        cols[0].label(
            egui::RichText::new(format!("PLAYERS ({})", players.len()))
                .strong()
                .color(egui_colors::ACCENT_GOLD),
        );
        if players.is_empty() {
            cols[0].label(egui::RichText::new("No players.").color(egui_colors::TEXT_MUTED));
        } else {
            let mut sorted: Vec<&StatusPlayer> = players.iter().collect();
            sorted.sort_by_key(|p| std::cmp::Reverse(p.score));
            egui::ScrollArea::vertical()
                .id_salt(format!("{id}_players"))
                .max_height(170.0)
                .show(&mut cols[0], |ui| {
                    egui::Grid::new(format!("{id}_players_grid"))
                        .num_columns(3)
                        .striped(true)
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new("NAME").color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("SCORE").color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("PING").color(egui_colors::TEXT_MUTED));
                            ui.end_row();
                            for p in sorted {
                                label_quake_colored(ui, &p.name);
                                ui.label(egui::RichText::new(p.score.to_string()).monospace());
                                let ping = if p.ping == 0 {
                                    "BOT".to_owned()
                                } else {
                                    format!("{} ms", p.ping)
                                };
                                ui.label(egui::RichText::new(ping).monospace());
                                ui.end_row();
                            }
                        });
                });
        }

        cols[1].label(
            egui::RichText::new("SERVER INFO")
                .strong()
                .color(egui_colors::ACCENT_GOLD),
        );
        match info.filter(|i| !i.is_empty()) {
            None => {
                cols[1].label(
                    egui::RichText::new("Waiting for reply...").color(egui_colors::TEXT_MUTED),
                );
            }
            Some(info) => {
                let mut pairs: Vec<(&str, &str)> = info.iter().collect();
                pairs.sort_by_key(|(k, _)| k.to_ascii_lowercase());
                egui::ScrollArea::vertical()
                    .id_salt(format!("{id}_info"))
                    .max_height(170.0)
                    .show(&mut cols[1], |ui| {
                        egui::Grid::new(format!("{id}_info_grid"))
                            .num_columns(2)
                            .striped(true)
                            .show(ui, |ui| {
                                for (k, v) in pairs {
                                    ui.label(
                                        egui::RichText::new(k)
                                            .monospace()
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                    label_quake_colored(ui, v);
                                    ui.end_row();
                                }
                            });
                    });
            }
        }
    });
}

fn tri_button(ui: &mut egui::Ui, label: &str, value: &mut TriFilter) {
    let active = *value != TriFilter::Any;
    if ui
        .selectable_label(active, format!("{label}{}", value.suffix()))
        .on_hover_text("Click to cycle: any / only with / only without")
        .clicked()
    {
        *value = value.cycle();
    }
}

#[allow(clippy::too_many_lines)]
fn render_server_browser(
    ctx: &egui::Context,
    next_screen: &mut NextState<UiScreen>,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
    pings: &mut MessageWriter<BrowserPingRequest>,
    connection: &mut ConnectionUiState,
) {
    let mut toggle_fav: Option<SocketAddr> = None;
    let mut connect_to: Option<String> = None;
    let mut select: Option<SocketAddr> = None;
    let mut refresh_one: Option<SocketAddr> = None;
    let mut remove_recent: Option<SocketAddr> = None;

    egui::Window::new("SERVER BROWSER — PROTOCOL 84 / ET:LEGACY")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(true)
        .default_size([1000.0, 600.0])
        .show(ctx, |ui| {
            // Top bar: navigation, source tabs, Refresh, and Direct Connect
            ui.horizontal(|ui| {
                if ui.button("← Main Menu").clicked() {
                    next_screen.set(UiScreen::MainMenu);
                }
                for source in [
                    BrowserSource::Internet,
                    BrowserSource::Lan,
                    BrowserSource::Favourites,
                    BrowserSource::Recent,
                ] {
                    if ui
                        .selectable_label(extras.source == source, source.label())
                        .clicked()
                    {
                        extras.source = source;
                    }
                }
                browser.lan_mode = extras.source == BrowserSource::Lan;
                let refresh_label = match extras.source {
                    BrowserSource::Internet => "Refresh Master List",
                    BrowserSource::Lan => "Refresh LAN",
                    BrowserSource::Favourites => "Refresh Favourites",
                    BrowserSource::Recent => "Refresh Recent",
                };
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(refresh_label)
                                .strong()
                                .color(egui_colors::BG_DARK),
                        )
                        .fill(egui_colors::ACCENT_GOLD),
                    )
                    .clicked()
                {
                    match extras.source {
                        BrowserSource::Internet => {
                            browser.status_message =
                                "Querying Protocol 84 master servers...".to_owned();
                            actions.write(ServerBrowserActionEvent::RefreshMasterList);
                        }
                        BrowserSource::Lan => {
                            browser.status_message = "Searching the local network...".to_owned();
                            actions.write(ServerBrowserActionEvent::RefreshLan);
                        }
                        BrowserSource::Favourites => {
                            browser.status_message = "Pinging favourites...".to_owned();
                            pings.write(BrowserPingRequest {
                                addresses: browser.favorites.iter().copied().collect(),
                                with_status: false,
                            });
                        }
                        BrowserSource::Recent => {
                            browser.status_message = "Pinging recent servers...".to_owned();
                            pings.write(BrowserPingRequest {
                                addresses: extras.recent.iter().map(|(a, _)| *a).collect(),
                                with_status: false,
                            });
                        }
                    }
                }
                if let Some(at) = extras.last_refresh {
                    ui.label(
                        egui::RichText::new(format!("Last refresh: {}", format_ago(at)))
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                }
            });
            ui.horizontal(|ui| {
                ui.label("Direct Connect:");
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut browser.direct_connect_addr)
                        .desired_width(180.0)
                        .hint_text("ip:port"),
                );
                let mut enter_pressed =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let pw = ui.add(
                    egui::TextEdit::singleline(&mut browser.direct_connect_password)
                        .password(true)
                        .desired_width(110.0)
                        .hint_text("password"),
                );
                enter_pressed |= pw.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Connect").clicked() || enter_pressed)
                    && !browser.direct_connect_addr.trim().is_empty()
                {
                    connect_to = Some(connect_target(
                        &browser.direct_connect_addr,
                        Some(browser.direct_connect_password.as_str()),
                    ));
                }
                if extras.source == BrowserSource::Favourites {
                    ui.separator();
                    ui.label("Add favourite:");
                    ui.add(
                        egui::TextEdit::singleline(&mut extras.add_favourite_input)
                            .desired_width(150.0)
                            .hint_text("ip[:port]"),
                    );
                    if ui.button("Add").clicked() {
                        match parse_server_address(&extras.add_favourite_input) {
                            Some(addr) => {
                                browser.favorites.insert(addr);
                                pings.write(BrowserPingRequest {
                                    addresses: vec![addr],
                                    with_status: false,
                                });
                                extras.add_favourite_input.clear();
                                extras.add_favourite_status = format!("Added {addr}.");
                            }
                            None => {
                                extras.add_favourite_status =
                                    "Enter an IP address, e.g. 192.0.2.1:27960".to_owned();
                            }
                        }
                    }
                    if !extras.add_favourite_status.is_empty() {
                        ui.label(
                            egui::RichText::new(&extras.add_favourite_status)
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                    }
                }
            });

            ui.separator();

            // Base filter controls row
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(
                    &mut browser.filter_compatible_only,
                    "Compatible (etmain / legacy) only",
                );
                ui.checkbox(&mut browser.filter_non_empty, "Non-empty");
                ui.checkbox(&mut browser.filter_not_full, "Not full");
                ui.separator();
                ui.label("Max Ping:");
                ui.add(egui::Slider::new(&mut browser.max_ping_ms, 0..=500).suffix(" ms"));
                ui.separator();
                ui.label("Search:");
                ui.add(
                    egui::TextEdit::singleline(&mut browser.search_text)
                        .desired_width(150.0)
                        .hint_text("name / map / mod"),
                );
                ui.toggle_value(&mut extras.show_filters, "More filters…");
            });
            browser.filter_favorites_only = false;

            if extras.show_filters {
                let filters = &mut extras.filters;
                ui.horizontal_wrapped(|ui| {
                    ui.label("Gametype:");
                    let current = filters
                        .gametype
                        .and_then(|g| usize::try_from(g).ok())
                        .and_then(|g| GAMETYPES.get(g))
                        .map_or("All", |(name, _)| *name);
                    egui::ComboBox::from_id_salt("browser_gametype_filter")
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut filters.gametype, None, "All");
                            for (i, (name, _)) in GAMETYPES.iter().enumerate() {
                                ui.selectable_value(
                                    &mut filters.gametype,
                                    i32::try_from(i).ok(),
                                    *name,
                                );
                            }
                        });
                    tri_button(ui, "Humans", &mut filters.humans);
                    tri_button(ui, "Password", &mut filters.password);
                    tri_button(ui, "Friendly fire", &mut filters.friendly_fire);
                    tri_button(ui, "Antilag", &mut filters.antilag);
                    tri_button(ui, "Max lives", &mut filters.maxlives);
                    tri_button(ui, "Weapon restrictions", &mut filters.weapons_restricted);
                    tri_button(ui, "Balanced teams", &mut filters.balanced_teams);
                    if ui.small_button("Reset").clicked() {
                        *filters = BrowserFilters::default();
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    for (label, text) in [
                        ("Map include", &mut filters.map_include),
                        ("Map exclude", &mut filters.map_exclude),
                        ("Name include", &mut filters.name_include),
                        ("Name exclude", &mut filters.name_exclude),
                    ] {
                        ui.label(format!("{label}:"));
                        ui.add(
                            egui::TextEdit::singleline(text)
                                .desired_width(110.0)
                                .hint_text("a, b, c"),
                        );
                    }
                });
            }

            ui.separator();

            // Sort header buttons
            ui.horizontal(|ui| {
                let sort_by = browser.sort_by;
                let sort_ascending = browser.sort_ascending;
                let sort_arrow = move |col: ServerSortColumn| -> &'static str {
                    if sort_by == col {
                        if sort_ascending { " ▲" } else { " ▼" }
                    } else {
                        ""
                    }
                };
                for (label, col) in [
                    ("Server Name", ServerSortColumn::Name),
                    ("Map", ServerSortColumn::Map),
                    ("Players", ServerSortColumn::Players),
                    ("Ping", ServerSortColumn::Ping),
                ] {
                    if ui.button(format!("{label}{}", sort_arrow(col))).clicked() {
                        browser.set_sort(col);
                    }
                }
            });

            ui.add_space(4.0);

            let rows = visible_rows(browser, extras);
            egui::ScrollArea::vertical()
                .id_salt("server_browser_rows")
                .max_height(280.0)
                .show(ui, |ui| {
                    if rows.is_empty() {
                        ui.add_space(16.0);
                        let hint = match extras.source {
                            BrowserSource::Favourites => "No favourites yet. Star a server or add one by IP.",
                            BrowserSource::Recent => "No recently joined servers.",
                            _ => "No servers match the active filters. Try disabling filters or clicking Refresh.",
                        };
                        ui.label(egui::RichText::new(hint).color(egui_colors::TEXT_MUTED));
                        return;
                    }

                    egui::Grid::new("server_browser_grid")
                        .num_columns(9)
                        .striped(true)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            for title in ["★", "🔒", "SERVER", "MAP", "TYPE", "PLAYERS", "PING", "MOD", "ACTION"] {
                                ui.label(egui::RichText::new(title).strong().color(egui_colors::TEXT_MUTED));
                            }
                            ui.end_row();

                            for srv in &rows {
                                let is_fav = browser.is_favorite(srv.address);
                                if ui
                                    .button(egui::RichText::new(if is_fav { "★" } else { "☆" }).color(
                                        if is_fav {
                                            egui_colors::ACCENT_GOLD
                                        } else {
                                            egui_colors::TEXT_MUTED
                                        },
                                    ))
                                    .on_hover_text(if is_fav { "Remove favourite" } else { "Add favourite" })
                                    .clicked()
                                {
                                    toggle_fav = Some(srv.address);
                                }

                                ui.label(if srv.needs_password { "🔒" } else { "" });

                                let selected = browser.selected == Some(srv.address);
                                let name_resp = label_quake_colored(ui, &srv.hostname)
                                    .interact(egui::Sense::click())
                                    .on_hover_text(format!("{}  (double-click to join)", srv.address));
                                if selected {
                                    ui.painter().rect_stroke(
                                        name_resp.rect.expand(2.0),
                                        egui::CornerRadius::ZERO,
                                        egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                                if name_resp.clicked() {
                                    select = Some(srv.address);
                                }
                                let double_clicked = name_resp.double_clicked();

                                ui.label(egui::RichText::new(&srv.map_name).monospace());

                                let gametype = extras
                                    .infos
                                    .get(&srv.address)
                                    .and_then(|i| i.get("gametype"))
                                    .and_then(|v| v.trim().parse::<i32>().ok());
                                ui.label(egui::RichText::new(gametype_short(gametype)).monospace());

                                let players_text = if srv.bot_players > 0 {
                                    format!(
                                        "{} (+{}b) / {}",
                                        srv.human_players, srv.bot_players, srv.max_players
                                    )
                                } else {
                                    format!("{} / {}", srv.human_players, srv.max_players)
                                };
                                ui.label(egui::RichText::new(players_text).monospace());

                                let ping_color = if srv.ping_ms < 60 {
                                    egui_colors::ACCENT_COMPATIBLE
                                } else if srv.ping_ms < 130 {
                                    egui_colors::ACCENT_GOLD
                                } else {
                                    egui_colors::ACCENT_CRIMSON
                                };
                                let ping_text = if srv.ping_ms >= crate::bridge::master::UNREACHABLE_PING_MS {
                                    "---".to_owned()
                                } else {
                                    format!("{} ms", srv.ping_ms)
                                };
                                ui.label(egui::RichText::new(ping_text).monospace().color(ping_color));

                                match &srv.compatibility {
                                    ModCompatibility::Compatible => {
                                        let fs_game = if srv.fs_game.is_empty() { "?" } else { srv.fs_game.as_str() };
                                        ui.label(
                                            egui::RichText::new(format!("● {fs_game}"))
                                                .strong()
                                                .color(egui_colors::ACCENT_COMPATIBLE),
                                        )
                                        .on_hover_text(
                                            "Supported etmain / ET:Legacy Protocol 84 server.",
                                        );
                                    }
                                    ModCompatibility::Unsupported { mod_name, reason } => {
                                        ui.label(
                                            egui::RichText::new(format!("✖ {mod_name}"))
                                                .strong()
                                                .color(egui_colors::ACCENT_CRIMSON),
                                        )
                                        .on_hover_text(reason);
                                    }
                                }

                                ui.horizontal(|ui| {
                                    let can_join = srv.compatibility.is_compatible();
                                    let join_btn = ui.add_enabled(can_join, egui::Button::new("Join"));
                                    if join_btn.clicked() || (double_clicked && can_join) {
                                        browser.selected = Some(srv.address);
                                        if srv.needs_password {
                                            // `g_needpass`: ask before connecting.
                                            connection.dialog = Some(ConnectionDialog::Password {
                                                server: srv.address.to_string(),
                                                message: String::new(),
                                                input: String::new(),
                                            });
                                        } else {
                                            connect_to = Some(srv.address.to_string());
                                        }
                                    }
                                    if extras.source == BrowserSource::Recent
                                        && ui.small_button("✖").on_hover_text("Remove from recent").clicked()
                                    {
                                        remove_recent = Some(srv.address);
                                    }
                                });
                                ui.end_row();
                            }
                        });
                });

            if let Some(sel) = browser.selected {
                let entry = browser
                    .servers
                    .iter()
                    .find(|s| s.address == sel)
                    .cloned()
                    .unwrap_or_else(|| placeholder_entry(sel, extras.known_name(sel)));
                ui.separator();
                ui.horizontal(|ui| {
                    label_quake_colored(ui, &entry.hostname);
                    ui.label(
                        egui::RichText::new(format!("{}  •  {}  •  {}", entry.address, entry.map_name, entry.fs_game))
                            .monospace()
                            .color(egui_colors::TEXT_MUTED),
                    );
                    if ui.small_button("⟳ Refresh").clicked() {
                        refresh_one = Some(sel);
                    }
                    let is_fav = browser.is_favorite(sel);
                    if ui
                        .small_button(if is_fav { "★ Unfavourite" } else { "☆ Favourite" })
                        .clicked()
                    {
                        toggle_fav = Some(sel);
                    }
                });
                let info = extras.status_infos.get(&sel).or_else(|| extras.infos.get(&sel));
                render_server_details(ui, "browser_details", &browser.selected_players, info);
            }

            ui.separator();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "{} shown / {} total  •  {}",
                        rows.len(),
                        browser.servers.len(),
                        browser.status_message
                    ))
                    .size(12.0)
                    .color(egui_colors::TEXT_MUTED),
                );
            });
        });

    if let Some(addr) = toggle_fav
        && !browser.toggle_favorite(addr)
    {
        extras.favourite_names.remove(&addr);
    }
    if let Some(addr) = remove_recent {
        extras.recent.retain(|(a, _)| *a != addr);
    }
    if let Some(addr) = select
        && browser.selected != Some(addr)
    {
        browser.selected = Some(addr);
        browser.selected_players.clear();
        actions.write(ServerBrowserActionEvent::RequestStatus(addr));
    }
    if let Some(addr) = refresh_one {
        browser.selected_players.clear();
        pings.write(BrowserPingRequest {
            addresses: vec![addr],
            with_status: true,
        });
    }
    if let Some(addr_str) = connect_to {
        browser.status_message = format!("Connecting to {addr_str}...");
        actions.write(ServerBrowserActionEvent::ConnectTo(addr_str));
    }
}

fn render_download_modal(
    ctx: &egui::Context,
    next_screen: &mut NextState<UiScreen>,
    download: &mut DownloadOverlayState,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
) {
    egui::Window::new("DOWNLOADING SERVER ASSETS")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([480.0, 190.0])
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("[{}]", download.transport_label))
                        .monospace()
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.label(
                    egui::RichText::new(&download.file_name)
                        .strong()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
            });
            ui.add_space(8.0);

            let frac = download.progress_fraction().unwrap_or(0.0);
            let bar_text = match download.total_bytes {
                Some(total) => format!(
                    "{:.1}%  ({} / {})",
                    frac * 100.0,
                    format_bytes(download.bytes_received),
                    format_bytes(total)
                ),
                None => format!("{} downloaded", format_bytes(download.bytes_received)),
            };
            ui.add(
                egui::ProgressBar::new(frac)
                    .text(bar_text)
                    .fill(egui_colors::ACCENT_GOLD),
            );

            ui.add_space(6.0);
            let speed_str = format!("{}/s", format_bytes(download.speed_bytes_per_sec as u64));
            let eta_str = match download.eta_secs() {
                Some(secs) => format_eta(secs),
                None => "Estimating...".to_owned(),
            };
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Speed: {speed_str}"))
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("ETA: {eta_str}"))
                        .monospace()
                        .color(egui_colors::TEXT_MUTED),
                );
            });

            if let Some(err) = &download.error_message {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(err)
                        .strong()
                        .color(egui_colors::ACCENT_CRIMSON),
                );
            }

            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(egui::Button::new("Cancel Download").fill(egui_colors::ACCENT_CRIMSON))
                    .clicked()
                {
                    download.cancel_requested = true;
                    download.active = false;
                    actions.write(ServerBrowserActionEvent::CancelDownload);
                    next_screen.set(UiScreen::ServerBrowser);
                }
            });
        });
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_eta(secs: f64) -> String {
    let total = secs.ceil().max(0.0) as u64;
    let mins = total / 60;
    let rem = total % 60;
    if mins > 0 {
        format!("{mins}m {rem:02}s")
    } else {
        format!("{rem}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(addr: &str, name: &str, humans: u32, bots: u32) -> ServerEntry {
        let mut e = placeholder_entry(addr.parse().unwrap(), Some(name));
        e.map_name = "oasis".to_owned();
        e.fs_game = "legacy".to_owned();
        e.human_players = humans;
        e.bot_players = bots;
        e.max_players = 20;
        e.ping_ms = 40;
        e
    }

    #[test]
    fn favourites_and_recents_round_trip_through_the_list_file() {
        let a: SocketAddr = "192.0.2.1:27960".parse().unwrap();
        let b: SocketAddr = "[2001:db8::1]:27961".parse().unwrap();
        let list = vec![(a, "^1Gold ^7Server".to_owned()), (b, String::new())];
        let text = format_server_list(&list);
        assert_eq!(parse_server_list(&text), list);

        // Written to disk and read back (restart).
        let dir = std::env::temp_dir().join(format!("etgold-browser-{}", std::process::id()));
        let path = dir.join("profiles/test").join(RECENT_FILE);
        write_list(&path, &list);
        assert_eq!(read_list(&path), list);
        let _ = std::fs::remove_dir_all(&dir);

        // Garbage and duplicates are skipped; a bare IP gets the default port.
        let parsed =
            parse_server_list("// comment\nnot-an-address\n192.0.2.1\n192.0.2.1:27960 dup\n");
        assert_eq!(parsed, vec![(a, String::new())]);
    }

    #[test]
    fn recent_list_moves_to_front_dedupes_and_caps() {
        let mut recent = Vec::new();
        for port in 0..40u16 {
            push_recent(
                &mut recent,
                SocketAddr::from(([192, 0, 2, 1], 27000 + port)),
                "x",
            );
        }
        assert_eq!(recent.len(), MAX_RECENT);
        let first: SocketAddr = "192.0.2.1:27039".parse().unwrap();
        assert_eq!(recent[0].0, first);
        let old: SocketAddr = "192.0.2.1:27020".parse().unwrap();
        push_recent(&mut recent, old, "");
        assert_eq!(
            recent[0],
            (old, "x".to_owned()),
            "empty name keeps the known one"
        );
        assert_eq!(recent.iter().filter(|(a, _)| *a == old).count(), 1);
    }

    #[test]
    fn humans_filter_hides_bot_filled_servers() {
        let filters = BrowserFilters {
            humans: TriFilter::With,
            ..BrowserFilters::default()
        };
        assert!(!filters.passes(&entry("192.0.2.1:27960", "Bots", 0, 12), None));
        assert!(filters.passes(&entry("192.0.2.2:27960", "Mixed", 3, 9), None));
        let without = BrowserFilters {
            humans: TriFilter::Without,
            ..BrowserFilters::default()
        };
        assert!(without.passes(&entry("192.0.2.1:27960", "Bots", 0, 12), None));
    }

    #[test]
    fn etlegacy_info_filters_and_name_map_lists() {
        let srv = entry("192.0.2.1:27960", "^1Fun ^7Server", 4, 0);
        let info = InfoString::parse(
            r"\gametype\4\friendlyFire\1\g_antilag\1\maxlives\0\weaprestrict\60\balancedteams\0",
        );
        let pass = |f: BrowserFilters| f.passes(&srv, Some(&info));
        assert!(pass(BrowserFilters {
            gametype: Some(4),
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            gametype: Some(3),
            ..Default::default()
        }));
        assert!(pass(BrowserFilters {
            friendly_fire: TriFilter::With,
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            antilag: TriFilter::Without,
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            maxlives: TriFilter::With,
            ..Default::default()
        }));
        assert!(pass(BrowserFilters {
            weapons_restricted: TriFilter::With,
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            balanced_teams: TriFilter::With,
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            password: TriFilter::With,
            ..Default::default()
        }));
        assert!(pass(BrowserFilters {
            name_include: "fun, other".into(),
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            name_exclude: "FUN".into(),
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            map_include: "goldrush".into(),
            ..Default::default()
        }));
        assert!(!pass(BrowserFilters {
            map_exclude: "oas".into(),
            ..Default::default()
        }));
        assert_eq!(gametype_short(Some(3)), "SW");
        assert_eq!(gametype_short(None), "?");
    }

    #[test]
    fn tabs_split_sources_and_list_offline_favourites() {
        let mut browser = ServerBrowserState {
            filter_compatible_only: false,
            ..ServerBrowserState::default()
        };
        let net = entry("192.0.2.1:27960", "Net", 1, 0);
        let lan = entry("10.0.0.2:27960", "Lan", 1, 0);
        browser.servers = vec![net.clone(), lan.clone()];
        let offline: SocketAddr = "192.0.2.9:27960".parse().unwrap();
        browser.favorites.insert(offline);
        let mut extras = BrowserExtras::default();
        extras.row_sources.insert(lan.address, ServerSource::Lan);
        extras.favourite_names.insert(offline, "Old Fav".to_owned());

        let names = |extras: &BrowserExtras| -> Vec<String> {
            visible_rows(&browser, extras)
                .into_iter()
                .map(|e| e.hostname)
                .collect()
        };
        assert_eq!(names(&extras), vec!["Net"]);
        extras.source = BrowserSource::Lan;
        assert_eq!(names(&extras), vec!["Lan"]);
        extras.source = BrowserSource::Favourites;
        assert_eq!(names(&extras), vec!["Old Fav"]);
        extras.source = BrowserSource::Recent;
        push_recent(&mut extras.recent, net.address, "Net");
        assert_eq!(names(&extras), vec!["Net"]);
    }
}
