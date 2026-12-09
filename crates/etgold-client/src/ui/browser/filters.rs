//! Server list source, filters and their persisted `ui_browser*` cvars.

use super::*;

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

    /// `ui_browserShow*` cvar value (`0` any, `1` only with, `2` only without).
    #[must_use]
    pub const fn from_cvar(value: i32) -> Self {
        match value {
            1 => Self::With,
            2 => Self::Without,
            _ => Self::Any,
        }
    }

    /// Inverse of [`Self::from_cvar`].
    #[must_use]
    pub const fn to_cvar(self) -> i32 {
        match self {
            Self::Any => 0,
            Self::With => 1,
            Self::Without => 2,
        }
    }

    pub(super) const fn suffix(self) -> &'static str {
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
    ("Territory", "TER"),
    ("Frontline", "FL"),
    ("Conquest", "CONQ"),
];

/// Short gametype column label for a `gametype` info value.
#[must_use]
pub fn gametype_short(gametype: Option<i32>) -> &'static str {
    gametype
        .and_then(|g| usize::try_from(g).ok())
        .and_then(|g| GAMETYPES.get(g))
        .map_or("?", |(_, short)| *short)
}

/// Full display label for a `gametype` info value.
#[must_use]
pub fn gametype_label(gametype: Option<i32>) -> &'static str {
    gametype
        .and_then(|g| usize::try_from(g).ok())
        .and_then(|g| GAMETYPES.get(g))
        .map_or("Unknown", |(name, _)| *name)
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
    /// `ui_browserShowPure` (`sv_pure`).
    pub pure: TriFilter,
    /// Comma-separated map substrings; a server must match one (empty = all).
    pub map_include: String,
    /// Comma-separated map substrings; matching servers are hidden.
    pub map_exclude: String,
    /// Comma-separated server-name substrings; a server must match one (empty = all).
    pub name_include: String,
    /// Comma-separated server-name substrings; matching servers are hidden.
    pub name_exclude: String,
}

impl BrowserFilters {
    /// Counts how many advanced rule/pattern filters are actively constraining the server list.
    #[must_use]
    pub fn active_advanced_count(&self) -> usize {
        let mut count = 0;
        if self.gametype.is_some() {
            count += 1;
        }
        for tri in [
            self.password,
            self.friendly_fire,
            self.antilag,
            self.maxlives,
            self.weapons_restricted,
            self.balanced_teams,
            self.pure,
        ] {
            if tri != TriFilter::Any {
                count += 1;
            }
        }
        for text in [
            &self.map_include,
            &self.map_exclude,
            &self.name_include,
            &self.name_exclude,
        ] {
            if !text.trim().is_empty() {
                count += 1;
            }
        }
        count
    }
}

/// Pre-parsed `getinfo` filter/sort fields for one server so filtering and sorting never
/// re-scan `InfoString` keys or re-parse integers on every cache rebuild.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ParsedServerInfo {
    /// Parsed `gametype` (`g_gametype`), if present and valid.
    pub gametype: Option<i32>,
    /// `friendlyFire != 0`.
    pub friendly_fire: bool,
    /// `g_antilag != 0`.
    pub antilag: bool,
    /// `maxlives != 0`.
    pub maxlives: bool,
    /// `weaprestrict` present and `!= 100`.
    pub weapons_restricted: bool,
    /// `balancedteams != 0`.
    pub balanced_teams: bool,
}

impl ParsedServerInfo {
    /// Parses all browser filter/sort flags from a `getinfo` [`InfoString`] in a single pass.
    #[must_use]
    pub fn from_info(info: &InfoString) -> Self {
        let mut parsed = Self::default();
        for (key, value) in info.iter() {
            if key.eq_ignore_ascii_case("gametype") {
                parsed.gametype = value.trim().parse::<i32>().ok();
            } else if key.eq_ignore_ascii_case("friendlyFire") {
                parsed.friendly_fire = value.trim().parse::<i32>().ok().is_some_and(|v| v != 0);
            } else if key.eq_ignore_ascii_case("g_antilag") {
                parsed.antilag = value.trim().parse::<i32>().ok().is_some_and(|v| v != 0);
            } else if key.eq_ignore_ascii_case("maxlives") {
                parsed.maxlives = value.trim().parse::<i32>().ok().is_some_and(|v| v != 0);
            } else if key.eq_ignore_ascii_case("weaprestrict") {
                parsed.weapons_restricted = value.trim().parse::<i32>().unwrap_or(100) != 100;
            } else if key.eq_ignore_ascii_case("balancedteams") {
                parsed.balanced_teams = value.trim().parse::<i32>().ok().is_some_and(|v| v != 0);
            }
        }
        parsed
    }
}

pub(super) fn split_terms(list: &str) -> impl Iterator<Item = String> + '_ {
    list.split(',')
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
}

fn has_any_term(list: &str) -> bool {
    list.split(',').any(|t| !t.trim().is_empty())
}

fn matches_terms(value_lower: &str, include: &[String], exclude: &[String]) -> bool {
    if !include.is_empty() && !include.iter().any(|t| value_lower.contains(t.as_str())) {
        return false;
    }
    !exclude.iter().any(|t| value_lower.contains(t.as_str()))
}

pub(super) fn matches_include_exclude(value: &str, include: &str, exclude: &str) -> bool {
    let value = value.to_ascii_lowercase();
    let mut includes = split_terms(include).peekable();
    if includes.peek().is_some() && !includes.any(|t| value.contains(&t)) {
        return false;
    }
    !split_terms(exclude).any(|t| value.contains(&t))
}

/// Pre-split, ASCII-lowercased include/exclude filter terms computed once per row-cache rebuild.
pub(super) struct CompiledBrowserFilters<'a> {
    filters: &'a BrowserFilters,
    map_include: Vec<String>,
    map_exclude: Vec<String>,
    name_include: Vec<String>,
    name_exclude: Vec<String>,
}

impl<'a> CompiledBrowserFilters<'a> {
    pub(super) fn new(filters: &'a BrowserFilters) -> Self {
        Self {
            filters,
            map_include: split_terms(&filters.map_include).collect(),
            map_exclude: split_terms(&filters.map_exclude).collect(),
            name_include: split_terms(&filters.name_include).collect(),
            name_exclude: split_terms(&filters.name_exclude).collect(),
        }
    }

    /// Whether `entry` passes every filter in [`BrowserFilters`] (caller checks client version).
    pub(super) fn passes(
        &self,
        entry: &ServerEntry,
        meta: Option<&crate::ui::state::ServerSearchMeta>,
        parsed: ParsedServerInfo,
    ) -> bool {
        if !self.filters.passes_flags(entry, parsed) {
            return false;
        }
        if !self.map_include.is_empty() || !self.map_exclude.is_empty() {
            let map_passes = match meta {
                Some(m) => matches_terms(&m.map_lower, &self.map_include, &self.map_exclude),
                None => matches_terms(
                    &entry.map_name.to_ascii_lowercase(),
                    &self.map_include,
                    &self.map_exclude,
                ),
            };
            if !map_passes {
                return false;
            }
        }
        if !self.name_include.is_empty() || !self.name_exclude.is_empty() {
            let name_passes = match meta {
                Some(m) => matches_terms(&m.hostname_lower, &self.name_include, &self.name_exclude),
                None => matches_terms(
                    &strip_colors(&entry.hostname).to_ascii_lowercase(),
                    &self.name_include,
                    &self.name_exclude,
                ),
            };
            if !name_passes {
                return false;
            }
        }
        true
    }
}

impl BrowserFilters {
    fn passes_flags(&self, entry: &ServerEntry, parsed: ParsedServerInfo) -> bool {
        if let Some(gt) = self.gametype
            && parsed.gametype != Some(gt)
        {
            return false;
        }
        self.humans.passes(entry.human_players > 0)
            && self.password.passes(entry.needs_password)
            && self.friendly_fire.passes(parsed.friendly_fire)
            && self.antilag.passes(parsed.antilag)
            && self.maxlives.passes(parsed.maxlives)
            && self.weapons_restricted.passes(parsed.weapons_restricted)
            && self.balanced_teams.passes(parsed.balanced_teams)
            && self.pure.passes(entry.pure)
    }

    /// Whether `entry` (with its `getinfo` reply `info`, if any) passes every filter.
    #[must_use]
    pub fn passes(&self, entry: &ServerEntry, info: Option<&InfoString>) -> bool {
        if !entry.is_supported_by_running_client() {
            return false;
        }
        let parsed = info.map(ParsedServerInfo::from_info).unwrap_or_default();
        if !self.passes_flags(entry, parsed) {
            return false;
        }
        if (has_any_term(&self.map_include) || has_any_term(&self.map_exclude))
            && !matches_include_exclude(&entry.map_name, &self.map_include, &self.map_exclude)
        {
            return false;
        }
        if (has_any_term(&self.name_include) || has_any_term(&self.name_exclude))
            && !matches_include_exclude(
                &strip_colors(&entry.hostname),
                &self.name_include,
                &self.name_exclude,
            )
        {
            return false;
        }
        true
    }
}

/// `ui_browserShow*` tri-state cvars, in [`BrowserFilters::tri_filters_mut`] order.
pub const BROWSER_TRI_CVARS: [&str; 8] = [
    "ui_browserShowHumans",
    "ui_browserShowPasswordProtected",
    "ui_browserShowFriendlyFire",
    "ui_browserShowAntilag",
    "ui_browserShowMaxlives",
    "ui_browserShowWeaponsRestricted",
    "ui_browserShowTeamBalanced",
    "ui_browserShowPure",
];

/// Free-text filter cvars (`ui_browserMapFilter` is ET:Legacy's; the rest are ETGold's), in
/// [`BrowserFilters::text_filters_mut`] order.
pub const BROWSER_TEXT_CVARS: [&str; 4] = [
    "ui_browserMapFilter",
    "ui_browserMapExclude",
    "ui_browserNameFilter",
    "ui_browserNameExclude",
];

impl BrowserFilters {
    /// The tri-state filters, in [`BROWSER_TRI_CVARS`] order.
    pub fn tri_filters_mut(&mut self) -> [&mut TriFilter; 8] {
        [
            &mut self.humans,
            &mut self.password,
            &mut self.friendly_fire,
            &mut self.antilag,
            &mut self.maxlives,
            &mut self.weapons_restricted,
            &mut self.balanced_teams,
            &mut self.pure,
        ]
    }

    /// The include / exclude text filters, in [`BROWSER_TEXT_CVARS`] order.
    pub fn text_filters_mut(&mut self) -> [&mut String; 4] {
        [
            &mut self.map_include,
            &mut self.map_exclude,
            &mut self.name_include,
            &mut self.name_exclude,
        ]
    }
}

/// `ui_netSource` value of a source tab (`AS_LOCAL` 0, `AS_GLOBAL` 1, `AS_FAVORITES` 2; ETGold
/// adds 3 for Recent).
#[must_use]
pub const fn net_source_cvar(source: BrowserSource) -> i32 {
    match source {
        BrowserSource::Lan => 0,
        BrowserSource::Internet => 1,
        BrowserSource::Favourites => 2,
        BrowserSource::Recent => 3,
    }
}

/// Inverse of [`net_source_cvar`] (unknown values fall back to Internet, the ET:Legacy default).
#[must_use]
pub const fn net_source_from_cvar(value: i32) -> BrowserSource {
    match value {
        0 => BrowserSource::Lan,
        2 => BrowserSource::Favourites,
        3 => BrowserSource::Recent,
        _ => BrowserSource::Internet,
    }
}

/// Server browser settings persisted in archived `ui_*` cvars across restarts (ET:Legacy
/// `ui_netSource`, `ui_joinGametype`, `ui_browserShow*`, `ui_browserMapFilter`, plus ETGold's
/// empty/full, compatibility, ping and name filters).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrowserPrefs {
    /// Source tab.
    pub source: BrowserSource,
    /// Extra filters (gametype, tri-states, include / exclude lists).
    pub filters: BrowserFilters,
    /// `ui_browserHideEmpty`.
    pub hide_empty: bool,
    /// `ui_browserHideFull`.
    pub hide_full: bool,
    /// `ui_browserCompatibleOnly`.
    pub compatible_only: bool,
    /// `ui_browserMaxPing` (`0` = unlimited).
    pub max_ping_ms: u32,
}

impl BrowserPrefs {
    /// Registers the archived cvars with the ETGold browser defaults.
    pub fn register_cvars(reg: &mut etgold_cvar::CvarRegistry) {
        let a = etgold_cvar::CvarFlags::ARCHIVE;
        let defaults = Self::from_state(&ServerBrowserState::default(), &BrowserExtras::default());
        let _ = reg.register_i32("ui_netSource", net_source_cvar(defaults.source), a);
        let _ = reg.register_i32("ui_joinGametype", -1, a);
        for name in BROWSER_TRI_CVARS {
            let _ = reg.register_i32(name, 0, a);
        }
        for name in BROWSER_TEXT_CVARS {
            let _ = reg.register(name, "", a);
        }
        let _ = reg.register_i32("ui_browserHideEmpty", i32::from(defaults.hide_empty), a);
        let _ = reg.register_i32("ui_browserHideFull", i32::from(defaults.hide_full), a);
        let _ = reg.register_i32(
            "ui_browserCompatibleOnly",
            i32::from(defaults.compatible_only),
            a,
        );
        let max_ping = i32::try_from(defaults.max_ping_ms).unwrap_or(i32::MAX);
        let _ = reg.register_i32("ui_browserMaxPing", max_ping, a);
    }

    /// Reads the persisted settings.
    #[must_use]
    pub fn from_cvars(reg: &etgold_cvar::CvarRegistry) -> Self {
        let int = |name: &str, default: i32| reg.get_i32(name).unwrap_or(default);
        let mut filters = BrowserFilters {
            gametype: Some(int("ui_joinGametype", -1))
                .filter(|g| usize::try_from(*g).is_ok_and(|g| g < GAMETYPES.len())),
            ..BrowserFilters::default()
        };
        for (slot, name) in filters.tri_filters_mut().into_iter().zip(BROWSER_TRI_CVARS) {
            *slot = TriFilter::from_cvar(int(name, 0));
        }
        for (slot, name) in filters
            .text_filters_mut()
            .into_iter()
            .zip(BROWSER_TEXT_CVARS)
        {
            reg.get_str(name).unwrap_or_default().clone_into(slot);
        }
        Self {
            source: net_source_from_cvar(int("ui_netSource", 1)),
            filters,
            hide_empty: int("ui_browserHideEmpty", 0) != 0,
            hide_full: int("ui_browserHideFull", 0) != 0,
            compatible_only: int("ui_browserCompatibleOnly", 1) != 0,
            max_ping_ms: int("ui_browserMaxPing", 250).max(0).unsigned_abs(),
        }
    }

    /// Captures the live browser settings.
    #[must_use]
    pub fn from_state(browser: &ServerBrowserState, extras: &BrowserExtras) -> Self {
        Self {
            source: extras.source,
            filters: extras.filters.clone(),
            hide_empty: browser.filter_non_empty,
            hide_full: browser.filter_not_full,
            compatible_only: browser.filter_compatible_only,
            max_ping_ms: browser.max_ping_ms,
        }
    }

    /// Applies the settings to the live browser state.
    pub fn apply_to(&self, browser: &mut ServerBrowserState, extras: &mut BrowserExtras) {
        extras.source = self.source;
        browser.lan_mode = self.source == BrowserSource::Lan;
        extras.filters.clone_from(&self.filters);
        browser.filter_non_empty = self.hide_empty;
        browser.filter_not_full = self.hide_full;
        browser.filter_compatible_only = self.compatible_only;
        browser.max_ping_ms = self.max_ping_ms;
    }

    /// Writes every setting that differs from `previous` into the cvars.
    pub fn write_cvars(&self, previous: &Self, reg: &mut etgold_cvar::CvarRegistry) {
        if self.source != previous.source {
            let _ = reg.set_i32("ui_netSource", net_source_cvar(self.source));
        }
        if self.filters.gametype != previous.filters.gametype {
            let _ = reg.set_i32("ui_joinGametype", self.filters.gametype.unwrap_or(-1));
        }
        let mut now = self.filters.clone();
        let mut before = previous.filters.clone();
        for ((cur, old), name) in now
            .tri_filters_mut()
            .into_iter()
            .zip(before.tri_filters_mut())
            .zip(BROWSER_TRI_CVARS)
        {
            if cur != old {
                let _ = reg.set_i32(name, cur.to_cvar());
            }
        }
        for ((cur, old), name) in now
            .text_filters_mut()
            .into_iter()
            .zip(before.text_filters_mut())
            .zip(BROWSER_TEXT_CVARS)
        {
            if cur != old {
                let _ = reg.set(name, cur);
            }
        }
        for (cur, old, name) in [
            (self.hide_empty, previous.hide_empty, "ui_browserHideEmpty"),
            (self.hide_full, previous.hide_full, "ui_browserHideFull"),
            (
                self.compatible_only,
                previous.compatible_only,
                "ui_browserCompatibleOnly",
            ),
        ] {
            if cur != old {
                let _ = reg.set_i32(name, i32::from(cur));
            }
        }
        if self.max_ping_ms != previous.max_ping_ms {
            let max_ping = i32::try_from(self.max_ping_ms).unwrap_or(i32::MAX);
            let _ = reg.set_i32("ui_browserMaxPing", max_ping);
        }
    }
}

/// `Startup`: registers the archived browser `ui_*` cvars ([`BrowserPrefs`]).
pub(super) fn register_browser_cvars_system(mut cvars: ResMut<CvarStore>) {
    BrowserPrefs::register_cvars(&mut cvars.0);
}

/// Last [`BrowserPrefs`] exchanged with the cvars and the cvar generation it was read at.
#[derive(Default)]
pub struct BrowserPrefsSync {
    synced: Option<(u64, BrowserPrefs)>,
}

/// `Update`: loads the browser source / filters from the archived `ui_*` cvars once the configs
/// ran (and whenever the console / a profile changes them), and writes UI changes back.
pub fn sync_browser_prefs_system(
    mut cvars: ResMut<CvarStore>,
    config: Option<Res<ConfigState>>,
    mut browser: ResMut<ServerBrowserState>,
    mut extras: ResMut<BrowserExtras>,
    mut sync: Local<BrowserPrefsSync>,
) {
    if !config.is_some_and(|c| c.is_loaded()) {
        return;
    }
    let generation = cvars.0.generation();
    let Some((seen, synced)) = sync.synced.as_mut() else {
        let prefs = BrowserPrefs::from_cvars(&cvars.0);
        prefs.apply_to(&mut browser, &mut extras);
        sync.synced = Some((generation, prefs));
        return;
    };
    if *seen != generation {
        *seen = generation;
        let from_cvars = BrowserPrefs::from_cvars(&cvars.0);
        if from_cvars != *synced {
            from_cvars.apply_to(&mut browser, &mut extras);
            *synced = from_cvars;
            return;
        }
    }
    if browser.is_changed() || extras.is_changed() {
        let now = BrowserPrefs::from_state(&browser, &extras);
        if now != *synced {
            now.write_cvars(synced, &mut cvars.0);
            *seen = cvars.0.generation();
            *synced = now;
        }
    }
}
