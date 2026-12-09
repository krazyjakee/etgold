//! Dedicated server configuration, Classic/Native mode selection, and
//! `sv_etgoldRequiredMessage` validation.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use etgold_net::{
    EtGoldServerMode, MAX_SERVER_FOG_DIST, MAX_SERVER_VIEW_DIST, MIN_SERVER_FOG_DIST,
    MIN_SERVER_VIEW_DIST, PORT_SERVER, SemVer,
};
use serde::{Deserialize, Serialize};

/// Stock Classic client ceiling (Protocol 84 `MAX_CLIENTS`).
pub const CLASSIC_MAX_CLIENTS: usize = 64;
/// Stock Classic entity ceiling (Protocol 84 `MAX_GENTITIES`).
pub const CLASSIC_MAX_GENTITIES: usize = 1024;
/// Extended Native client ceiling.
pub const NATIVE_MAX_CLIENTS: usize = 128;
/// Extended Native entity ceiling.
pub const NATIVE_MAX_GENTITIES: usize = 8192;
/// Highest stock W:ET / ET:Legacy gametype number (`GT_WOLF_MAPVOTE = 6`).
/// Gametypes above this (`>= 7`) are Native-only (ETGold territory modes).
pub const CLASSIC_MAX_GAMETYPE: i32 = 6;

/// Maximum byte/character length for `sv_etgoldRequiredMessage` (connection screen limit).
pub const MAX_ETGOLD_REQUIRED_MESSAGE_LEN: usize = 256;

/// Default ASCII-only rejection / disconnect message shown to legacy ET 2.60b and ET:Legacy
/// clients attempting to join an ETGold Native server (156 characters).
pub const DEFAULT_ETGOLD_REQUIRED_MESSAGE: &str = "This server runs ETGold large-battle mode and needs the free ETGold client. Download it at https://etgold.app - ETGold also plays on every ET:Legacy server.";

/// Default `sv_fps` (server simulation frame rate in Hz).
pub const DEFAULT_SV_FPS: u32 = 20;
/// Default client inactivity timeout (`sv_timeout`, seconds).
pub const DEFAULT_SV_TIMEOUT_SECS: u64 = 240;
/// Default zombie slot hold time (`sv_zombietime`, seconds).
pub const DEFAULT_SV_ZOMBIETIME_SECS: u64 = 2;
/// Default per-IP concurrent client cap (`sv_maxClientsPerIp`; `0` disables the cap).
pub const DEFAULT_SV_MAX_CLIENTS_PER_IP: usize = 8;
/// Default maximum per-client downstream rate (`sv_maxRate`, bytes/sec; `0` = unlimited,
/// capped at [`crate::client::MAX_UNBOUNDED_CLIENT_RATE_BPS`]).
///
/// Matches Quake 3 / ET:Legacy (`sv_maxRate 0`) so modern broadband clients and 64–128 player
/// Native `.egw` matches are not throttled at 25 KB/s out of the box. Operators on constrained
/// uplinks can still set an explicit byte/sec cap (e.g. `25000`).
pub const DEFAULT_SV_MAX_RATE: u32 = 0;
/// Default server-wide UDP `.pk3` download bandwidth (`sv_dlRate`, KB/s; `0` = unlimited).
///
/// ET:Legacy defaults to `100`. ETGold allows 10 MiB/s so a single downloader is only bounded by
/// its block window (about 1 MiB/s at low ping), while a map-change rush of many downloaders
/// still cannot flood the uplink.
pub const DEFAULT_SV_DL_RATE: u32 = 10_240;
/// Default `dedicated` mode (`2` = internet dedicated server announcing to master servers).
pub const DEFAULT_DEDICATED: u8 = 2;

/// Describes a map entry's requirements so the server can decide Classic vs Native mode at map
/// load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapDescriptor {
    /// Map stem (e.g. `"oasis"`, `"goldrush"`, `"ironvalley"`).
    pub name: String,
    /// `true` if the map uses the ETGold World (`.egw`) format instead of IBSP v47 (`.bsp`).
    pub is_egw_world: bool,
    /// Configured `sv_maxclients` for this map.
    pub max_clients: usize,
    /// Configured entity ceiling for this map (`1024` for Classic, up to `8192` for Native).
    pub max_entities: usize,
    /// Active `g_gametype` (`2 = Objective`, `3 = Stopwatch`, `4 = Campaign`, `5 = LMS`,
    /// `6 = Map Voting`, `>= 7` Native).
    pub gametype: i32,
    /// `true` if this map enables Native-only drivable vehicles.
    pub uses_vehicles: bool,
}

impl MapDescriptor {
    /// Build a standard Classic IBSP v47 map descriptor with stock limits.
    #[must_use]
    pub fn classic(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            is_egw_world: false,
            max_clients: 32,
            max_entities: CLASSIC_MAX_GENTITIES,
            gametype: 2,
            uses_vehicles: false,
        }
    }

    /// Build a Native-mode descriptor for an ETGold World (`.egw`) map.
    #[must_use]
    pub fn native_world(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            is_egw_world: true,
            max_clients: NATIVE_MAX_CLIENTS,
            max_entities: NATIVE_MAX_GENTITIES,
            gametype: 2,
            uses_vehicles: false,
        }
    }

    /// Decide whether this map requires [`EtGoldServerMode::Native`] or runs in
    /// [`EtGoldServerMode::Classic`].
    ///
    /// A server enters Native mode if any of the following hold:
    /// - the map uses the ETGold World (`.egw`) format,
    /// - configured player or entity limits exceed stock values (`> 64` clients or `> 1024` entities),
    /// - the map uses drivable vehicles, or
    /// - the gametype is a new Native gametype (`> 6`).
    #[must_use]
    pub const fn required_mode(&self) -> EtGoldServerMode {
        if self.is_egw_world
            || self.max_clients > CLASSIC_MAX_CLIENTS
            || self.max_entities > CLASSIC_MAX_GENTITIES
            || self.uses_vehicles
            || self.gametype > CLASSIC_MAX_GAMETYPE
        {
            EtGoldServerMode::Native
        } else {
            EtGoldServerMode::Classic
        }
    }
}

/// Validate an optional operator override for `sv_etgoldRequiredMessage`.
///
/// Returns `(effective_message, Option<rejection_warning>)`.
/// Overrides over [`MAX_ETGOLD_REQUIRED_MESSAGE_LEN`] (256) characters or containing high-ASCII
/// (`>= 0x80`) or control bytes (`\0`, `\r`, `\n`) are rejected, falling back to
/// [`DEFAULT_ETGOLD_REQUIRED_MESSAGE`].
#[must_use]
pub fn validate_etgold_required_message(override_msg: Option<&str>) -> (String, Option<String>) {
    let Some(raw) = override_msg else {
        return (DEFAULT_ETGOLD_REQUIRED_MESSAGE.to_owned(), None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (DEFAULT_ETGOLD_REQUIRED_MESSAGE.to_owned(), None);
    }
    if trimmed.len() > MAX_ETGOLD_REQUIRED_MESSAGE_LEN {
        return (
            DEFAULT_ETGOLD_REQUIRED_MESSAGE.to_owned(),
            Some(format!(
                "sv_etgoldRequiredMessage exceeds {MAX_ETGOLD_REQUIRED_MESSAGE_LEN} characters \
                 (got {}); using default message",
                trimmed.len()
            )),
        );
    }
    if !trimmed.is_ascii() {
        return (
            DEFAULT_ETGOLD_REQUIRED_MESSAGE.to_owned(),
            Some(
                "sv_etgoldRequiredMessage contains non-ASCII / high-ASCII bytes; \
                 using default message"
                    .to_owned(),
            ),
        );
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F || b == b'"') {
        return (
            DEFAULT_ETGOLD_REQUIRED_MESSAGE.to_owned(),
            Some(
                "sv_etgoldRequiredMessage contains control characters or quotes; \
                 using default message"
                    .to_owned(),
            ),
        );
    }
    (trimmed.to_owned(), None)
}

/// Inspect a configured map rotation for mixed Classic and Native maps.
///
/// Returns `Some(warning_text)` if the rotation mixes both modes, or `None` if all maps share a
/// single mode (or the rotation has fewer than two maps).
#[must_use]
pub fn check_mixed_map_rotation(rotation: &[MapDescriptor]) -> Option<String> {
    let mut has_classic = false;
    let mut has_native = false;
    let mut classic_names = Vec::new();
    let mut native_names = Vec::new();
    for map in rotation {
        match map.required_mode() {
            EtGoldServerMode::Classic => {
                has_classic = true;
                classic_names.push(map.name.as_str());
            }
            EtGoldServerMode::Native => {
                has_native = true;
                native_names.push(map.name.as_str());
            }
        }
    }
    if has_classic && has_native {
        Some(format!(
            "map rotation mixes Classic ({}) and Native ({}) maps; legacy ET 2.60b / ET:Legacy \
             clients will be disconnected when transitioning to a Native map — operators are \
             advised to run separate Classic and Native servers",
            classic_names.join(", "),
            native_names.join(", "),
        ))
    } else {
        None
    }
}

/// Top-level configuration for [`crate::DedicatedServer`].
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Local UDP bind address (default `0.0.0.0:27960`).
    pub bind_addr: SocketAddr,
    /// Optional explicit interface IP (`net_ip`, e.g. `"127.0.0.1"`, `"::"`, `"localhost"`).
    pub net_ip: Option<String>,
    /// Dedicated server mode (`dedicated`: `1` = LAN, `2` = internet with master heartbeats).
    pub dedicated: u8,
    /// Advertised server name (`sv_hostname`).
    pub hostname: String,
    /// Base game installation directory containing `etmain/` and `<fs_game>/` (`fs_basepath`).
    pub fs_basepath: PathBuf,
    /// Writable server home directory (`fs_homepath`).
    pub fs_homepath: PathBuf,
    /// Active mod directory (`fs_game`, e.g. `"legacy"` or `"etmain"`).
    pub fs_game: String,
    /// Optional `fs_basegame` layer between `fs_game` and `etmain`.
    pub fs_basegame: Option<String>,
    /// Maximum concurrent client slots (`sv_maxclients`).
    pub max_clients: usize,
    /// Maximum concurrent clients allowed from a single IP (`sv_maxClientsPerIp`; `0` = unlimited).
    pub sv_max_clients_per_ip: usize,
    /// Reserved private player slots (`sv_privateClients`).
    pub sv_private_clients: usize,
    /// Password granting access to reserved private slots (`sv_privatePassword`).
    pub sv_private_password: String,
    /// Server join password (`g_password`). Empty means public (no password required).
    pub g_password: String,
    /// Maximum per-client downstream rate in bytes/sec (`sv_maxRate`; `0` = unlimited).
    pub sv_max_rate: u32,
    /// Minimum client ping advertised/enforced (`sv_minPing`, ms; `0` = disabled).
    pub sv_min_ping: i32,
    /// Maximum client ping advertised/enforced (`sv_maxPing`, ms; `0` = disabled).
    pub sv_max_ping: i32,
    /// Whether anonymous connections are advertised as allowed (`sv_allowAnonymous`).
    pub sv_allow_anonymous: bool,
    /// Maximum entity count (`1024` Classic, up to `8192` Native).
    pub max_entities: usize,
    /// Active gametype (`g_gametype`, default `2` = Objective).
    pub gametype: i32,
    /// Server frame rate (`sv_fps`, default `20` Hz).
    pub sv_fps: u32,
    /// Enforce `sv_pure 1` pak verification.
    pub sv_pure: bool,
    /// Enable PunkBuster server gating & `PB_*` OOB routing (`sv_punkbuster`, default `false`).
    pub sv_punkbuster: bool,
    /// Allow client `.pk3` downloads (`sv_allowDownload`).
    pub sv_allow_download: bool,
    /// Serve ETGold clients over QUIC on the game port (`sv_quicDownload`); other clients keep
    /// the UDP block download.
    pub sv_quic_download: bool,
    /// `.pk3` download bandwidth in KB/s (`sv_dlRate`; `0` = unlimited), shared by all UDP
    /// downloads and, separately, by all QUIC downloads.
    pub sv_dl_rate: u32,
    /// Enable HTTP `DLTYPE_WWW` download redirects (`sv_wwwDownload`).
    pub sv_www_download: bool,
    /// HTTP base URL for `DLTYPE_WWW` redirects (`sv_wwwBaseURL`).
    pub sv_www_base_url: String,
    /// Disconnect clients while downloading over HTTP (`sv_wwwDlDisconnected`).
    pub sv_www_dl_disconnected: bool,
    /// Optional fallback web page URL (`sv_wwwFallbackURL`).
    pub sv_www_fallback_url: String,
    /// Optional RCON password (`rconPassword`). Empty disables RCON.
    pub rcon_password: String,
    /// Legacy master server list kept for backwards compatibility; prefer [`Self::sv_masters`].
    pub master_servers: Vec<String>,
    /// 5-slot `sv_master1..5` hostname/address entries (`None` = cleared slot).
    pub sv_masters: [Option<String>; 5],
    /// Initial CLI cvars `(name, value, CvarFlags::bits())` applied to `CvarRegistry` before
    /// `GAME_INIT`.
    pub initial_cvars: Vec<(String, String, u32)>,
    /// Optional operator override for `sv_etgoldRequiredMessage`.
    pub etgold_required_message_override: Option<String>,
    /// Minimum ETGold client version advertised in `etgold_min`.
    pub etgold_min_version: Option<SemVer>,
    /// Configured map rotation (checked at startup for mixed Classic/Native warnings).
    pub map_rotation: Vec<MapDescriptor>,
    /// Client inactivity timeout (`sv_timeout`).
    pub client_timeout: Duration,
    /// Zombie slot hold duration (`sv_zombietime`).
    pub zombie_timeout: Duration,
    /// Whether to advertise `etgold_mode` in `infoResponse` / `statusResponse` (`true` by default).
    pub advertise_etgold_info: bool,
    /// Server-enforced minimum view / occluder distance in Quake units (`sv_minViewDist`).
    /// `0.0` disables enforcement; positive values clamp to
    /// `MIN_SERVER_VIEW_DIST..=MAX_SERVER_VIEW_DIST`.
    pub sv_min_view_dist: f32,
    /// Server-enforced maximum fog visibility distance in Quake units (`sv_fogDist`).
    /// `0.0` disables enforcement; positive values clamp to
    /// `MIN_SERVER_FOG_DIST..=MAX_SERVER_FOG_DIST`.
    pub sv_fog_dist: f32,
}

/// Normalize a `sv_minViewDist` value (`<= 0.0` or non-finite -> `0.0` unset, positive -> clamped
/// to `MIN_SERVER_VIEW_DIST..=MAX_SERVER_VIEW_DIST`).
#[must_use]
pub fn normalize_server_view_dist(raw: f32) -> f32 {
    if !raw.is_finite() || raw <= 0.0 {
        0.0
    } else {
        raw.clamp(MIN_SERVER_VIEW_DIST, MAX_SERVER_VIEW_DIST)
    }
}

/// Normalize a `sv_fogDist` value (`<= 0.0` or non-finite -> `0.0` unset, positive -> clamped to
/// `MIN_SERVER_FOG_DIST..=MAX_SERVER_FOG_DIST`).
#[must_use]
pub fn normalize_server_fog_dist(raw: f32) -> f32 {
    if !raw.is_finite() || raw <= 0.0 {
        0.0
    } else {
        raw.clamp(MIN_SERVER_FOG_DIST, MAX_SERVER_FOG_DIST)
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT_SERVER),
            net_ip: None,
            dedicated: DEFAULT_DEDICATED,
            hostname: "ETGold Dedicated Server".to_owned(),
            fs_basepath: PathBuf::new(),
            fs_homepath: PathBuf::new(),
            fs_game: "etmain".to_owned(),
            fs_basegame: None,
            max_clients: 32,
            sv_max_clients_per_ip: DEFAULT_SV_MAX_CLIENTS_PER_IP,
            sv_private_clients: 0,
            sv_private_password: String::new(),
            g_password: String::new(),
            sv_max_rate: DEFAULT_SV_MAX_RATE,
            sv_min_ping: 0,
            sv_max_ping: 0,
            sv_allow_anonymous: false,
            max_entities: CLASSIC_MAX_GENTITIES,
            gametype: 2,
            sv_fps: DEFAULT_SV_FPS,
            sv_pure: true,
            sv_punkbuster: false,
            sv_allow_download: true,
            sv_quic_download: true,
            sv_dl_rate: DEFAULT_SV_DL_RATE,
            sv_www_download: false,
            sv_www_base_url: String::new(),
            sv_www_dl_disconnected: false,
            sv_www_fallback_url: String::new(),
            rcon_password: String::new(),
            master_servers: Vec::new(),
            sv_masters: [None, None, None, None, None],
            initial_cvars: Vec::new(),
            etgold_required_message_override: None,
            etgold_min_version: None,
            map_rotation: Vec::new(),
            client_timeout: Duration::from_secs(DEFAULT_SV_TIMEOUT_SECS),
            zombie_timeout: Duration::from_secs(DEFAULT_SV_ZOMBIETIME_SECS),
            advertise_etgold_info: true,
            sv_min_view_dist: 0.0,
            sv_fog_dist: 0.0,
        }
    }
}

impl ServerConfig {
    /// Set or clear one of the five canonical `sv_master1..5` slots (1-based index).
    ///
    /// Passing an empty or whitespace-only `value` clears the slot. Returns `false` if
    /// `slot_1_based` is outside `1..=5`.
    pub fn set_master_slot(&mut self, slot_1_based: usize, value: &str) -> bool {
        if !(1..=5).contains(&slot_1_based) {
            return false;
        }
        let trimmed = value.trim();
        self.sv_masters[slot_1_based - 1] = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        self.master_servers = self.sv_masters.iter().flatten().cloned().collect();
        true
    }

    /// Return the effective 5-slot `sv_master1..5` configuration, falling back to legacy
    /// [`Self::master_servers`] entries when all five slots are unset.
    #[must_use]
    pub fn effective_master_slots(&self) -> [Option<String>; 5] {
        if self.sv_masters.iter().any(Option::is_some) || self.master_servers.is_empty() {
            return self.sv_masters.clone();
        }
        let mut slots: [Option<String>; 5] = [None, None, None, None, None];
        for (slot, host) in slots.iter_mut().zip(self.master_servers.iter()) {
            let trimmed = host.trim();
            if !trimmed.is_empty() {
                *slot = Some(trimmed.to_owned());
            }
        }
        slots
    }

    /// Record an initial CLI cvar `(name, value, CvarFlags::bits())` to seed `CvarRegistry`
    /// before `GAME_INIT`. Updates in place (ORing flags) if the same cvar was already queued.
    pub fn set_initial_cvar(
        &mut self,
        name: impl Into<String>,
        value: impl Into<String>,
        flags: u32,
    ) {
        let name = name.into();
        let value = value.into();
        if let Some(existing) = self
            .initial_cvars
            .iter_mut()
            .find(|(k, _, _)| k.eq_ignore_ascii_case(&name))
        {
            existing.1 = value;
            existing.2 |= flags;
        } else {
            self.initial_cvars.push((name, value, flags));
        }
    }

    /// Resolve the effective UDP bind address, honoring [`Self::net_ip`] when configured.
    pub fn resolved_bind_addr(&self) -> Result<SocketAddr, String> {
        let Some(ref raw_ip) = self.net_ip else {
            return Ok(self.bind_addr);
        };
        let trimmed = raw_ip.trim();
        if trimmed.is_empty() || trimmed == "*" {
            return Ok(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                self.bind_addr.port(),
            ));
        }
        if trimmed.eq_ignore_ascii_case("localhost") {
            return Ok(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                self.bind_addr.port(),
            ));
        }
        let ip = trimmed
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .map_err(|_| format!("invalid net_ip '{trimmed}'"))?;
        Ok(SocketAddr::new(ip, self.bind_addr.port()))
    }
    /// Resolve the validated `sv_etgoldRequiredMessage`, logging a startup warning if an invalid
    /// operator override fell back to [`DEFAULT_ETGOLD_REQUIRED_MESSAGE`].
    #[must_use]
    pub fn resolved_etgold_required_message(&self) -> (String, Option<String>) {
        validate_etgold_required_message(self.etgold_required_message_override.as_deref())
    }

    /// Return the clamped server-enforced minimum view distance (`sv_minViewDist`), if active.
    #[must_use]
    pub fn effective_sv_min_view_dist(&self) -> Option<f32> {
        let normalized = normalize_server_view_dist(self.sv_min_view_dist);
        (normalized > 0.0).then_some(normalized)
    }

    /// Return the clamped server-enforced maximum fog distance (`sv_fogDist`), if active.
    #[must_use]
    pub fn effective_sv_fog_dist(&self) -> Option<f32> {
        let normalized = normalize_server_fog_dist(self.sv_fog_dist);
        (normalized > 0.0).then_some(normalized)
    }

    /// Compute the effective server view distance for interest filtering (`ObserverView`) starting
    /// from `default_dist`: `sv_minViewDist` raises the floor and `sv_fogDist` caps the ceiling.
    #[must_use]
    pub fn effective_view_distance(&self, default_dist: f32) -> f32 {
        let mut dist = default_dist;
        if let Some(min_view) = self.effective_sv_min_view_dist() {
            dist = dist.max(min_view);
        }
        if let Some(fog_dist) = self.effective_sv_fog_dist() {
            dist = dist.min(fog_dist);
        }
        dist
    }

    /// Build a [`MapDescriptor`] for `map_name` using this server's configured limits and gametype.
    #[must_use]
    pub fn descriptor_for_map(
        &self,
        map_name: impl Into<String>,
        is_egw_world: bool,
        uses_vehicles: bool,
    ) -> MapDescriptor {
        MapDescriptor {
            name: map_name.into(),
            is_egw_world,
            max_clients: self.max_clients,
            max_entities: self.max_entities,
            gametype: self.gametype,
            uses_vehicles,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_required_message_matches_plan_spec() {
        assert_eq!(DEFAULT_ETGOLD_REQUIRED_MESSAGE.len(), 156);
        assert!(DEFAULT_ETGOLD_REQUIRED_MESSAGE.is_ascii());
        assert!(DEFAULT_ETGOLD_REQUIRED_MESSAGE.contains("https://etgold.app"));
        assert!(!DEFAULT_ETGOLD_REQUIRED_MESSAGE.contains('\u{2014}'));
        assert!(!DEFAULT_ETGOLD_REQUIRED_MESSAGE.contains('^'));

        let (msg, warn) = validate_etgold_required_message(None);
        assert_eq!(msg, DEFAULT_ETGOLD_REQUIRED_MESSAGE);
        assert!(warn.is_none());
    }

    #[test]
    fn required_message_validation_rejects_too_long_and_high_ascii() {
        let valid_custom = "Join with ETGold from https://etgold.app";
        let (msg, warn) = validate_etgold_required_message(Some(valid_custom));
        assert_eq!(msg, valid_custom);
        assert!(warn.is_none());

        // Exact 256-byte ASCII message is accepted.
        let exact_256 = "a".repeat(MAX_ETGOLD_REQUIRED_MESSAGE_LEN);
        let (msg, warn) = validate_etgold_required_message(Some(&exact_256));
        assert_eq!(msg, exact_256);
        assert!(warn.is_none());

        // 257-byte message is rejected and falls back to default.
        let too_long = "a".repeat(MAX_ETGOLD_REQUIRED_MESSAGE_LEN + 1);
        let (msg, warn) = validate_etgold_required_message(Some(&too_long));
        assert_eq!(msg, DEFAULT_ETGOLD_REQUIRED_MESSAGE);
        assert!(warn.is_some());

        // High-ASCII / UTF-8 (e.g. em dash or umlaut) is rejected and falls back to default.
        let non_ascii = "ETGold required \u{2014} download at https://etgold.app";
        let (msg, warn) = validate_etgold_required_message(Some(non_ascii));
        assert_eq!(msg, DEFAULT_ETGOLD_REQUIRED_MESSAGE);
        assert!(warn.is_some());

        // Newline / quote injection is rejected.
        let newline = "Line 1\nLine 2";
        let (msg, warn) = validate_etgold_required_message(Some(newline));
        assert_eq!(msg, DEFAULT_ETGOLD_REQUIRED_MESSAGE);
        assert!(warn.is_some());
    }

    #[test]
    fn mode_selection_covers_all_native_triggers() {
        let classic = MapDescriptor::classic("oasis");
        assert_eq!(classic.required_mode(), EtGoldServerMode::Classic);

        let egw = MapDescriptor::native_world("ironvalley");
        assert_eq!(egw.required_mode(), EtGoldServerMode::Native);

        let mut high_clients = MapDescriptor::classic("oasis");
        high_clients.max_clients = 65;
        assert_eq!(high_clients.required_mode(), EtGoldServerMode::Native);

        let mut high_ents = MapDescriptor::classic("oasis");
        high_ents.max_entities = 2048;
        assert_eq!(high_ents.required_mode(), EtGoldServerMode::Native);

        // ET:Legacy Map Voting (`GT_WOLF_MAPVOTE = 6`) stays Classic on IBSP maps so `qagame`
        // runs the end-of-round map vote; gametypes above 6 enter Native mode.
        let mut mapvote_gt = MapDescriptor::classic("oasis");
        mapvote_gt.gametype = 6;
        assert_eq!(mapvote_gt.required_mode(), EtGoldServerMode::Classic);

        let mut new_gt = MapDescriptor::classic("oasis");
        new_gt.gametype = 7;
        assert_eq!(new_gt.required_mode(), EtGoldServerMode::Native);

        let mut vehicles = MapDescriptor::classic("oasis");
        vehicles.uses_vehicles = true;
        assert_eq!(vehicles.required_mode(), EtGoldServerMode::Native);
    }

    #[test]
    fn mixed_rotation_warning_triggers_only_when_modes_mix() {
        let classic_only = vec![
            MapDescriptor::classic("oasis"),
            MapDescriptor::classic("goldrush"),
        ];
        assert!(check_mixed_map_rotation(&classic_only).is_none());

        let native_only = vec![
            MapDescriptor::native_world("ironvalley"),
            MapDescriptor::native_world("frontline_valley"),
        ];
        assert!(check_mixed_map_rotation(&native_only).is_none());

        let mixed = vec![
            MapDescriptor::classic("oasis"),
            MapDescriptor::native_world("ironvalley"),
        ];
        let warning = check_mixed_map_rotation(&mixed).expect("mixed rotation should warn");
        assert!(warning.contains("oasis"));
        assert!(warning.contains("ironvalley"));
    }

    #[test]
    fn master_slots_replace_clear_and_fallback_from_legacy_vec() {
        let mut cfg = ServerConfig::default();
        assert!(!cfg.set_master_slot(0, "master.example.com"));
        assert!(!cfg.set_master_slot(6, "master.example.com"));
        assert!(cfg.set_master_slot(1, "master1.example.com"));
        assert!(cfg.set_master_slot(1, "master1-override.example.com"));
        assert!(cfg.set_master_slot(3, "2001:db8::1"));
        assert_eq!(
            cfg.sv_masters[0].as_deref(),
            Some("master1-override.example.com")
        );
        assert_eq!(cfg.sv_masters[2].as_deref(), Some("2001:db8::1"));
        // Clearing slot 1 with empty string removes it cleanly.
        assert!(cfg.set_master_slot(1, ""));
        assert!(cfg.sv_masters[0].is_none());
        assert_eq!(cfg.master_servers, vec!["2001:db8::1".to_owned()]);

        // Legacy `master_servers` populates `effective_master_slots` when `sv_masters` is empty.
        let legacy = ServerConfig {
            master_servers: vec!["legacy.example.com".to_owned()],
            ..ServerConfig::default()
        };
        assert_eq!(
            legacy.effective_master_slots()[0].as_deref(),
            Some("legacy.example.com")
        );
    }

    #[test]
    fn resolved_bind_addr_and_initial_cvars_work() {
        let mut cfg = ServerConfig {
            net_ip: Some("127.0.0.1".to_owned()),
            ..ServerConfig::default()
        };
        assert_eq!(
            cfg.resolved_bind_addr().unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PORT_SERVER)
        );
        cfg.net_ip = Some("localhost".to_owned());
        assert_eq!(
            cfg.resolved_bind_addr().unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PORT_SERVER)
        );
        cfg.net_ip = Some("2001:db8::1".to_owned());
        assert_eq!(
            cfg.resolved_bind_addr().unwrap().to_string(),
            format!("[2001:db8::1]:{PORT_SERVER}")
        );
        cfg.net_ip = Some("not-an-ip".to_owned());
        assert!(cfg.resolved_bind_addr().is_err());

        cfg.set_initial_cvar("timelimit", "15", 0x0004);
        cfg.set_initial_cvar("TIMELIMIT", "20", 0x0001);
        assert_eq!(cfg.initial_cvars.len(), 1);
        assert_eq!(cfg.initial_cvars[0].1, "20");
        assert_eq!(cfg.initial_cvars[0].2, 0x0005);
    }

    #[test]
    fn server_view_and_fog_dist_clamp_and_combine() {
        let mut cfg = ServerConfig::default();
        assert_eq!(cfg.sv_min_view_dist, 0.0);
        assert_eq!(cfg.sv_fog_dist, 0.0);
        assert_eq!(cfg.effective_sv_min_view_dist(), None);
        assert_eq!(cfg.effective_sv_fog_dist(), None);
        assert_eq!(cfg.effective_view_distance(16_384.0), 16_384.0);

        cfg.sv_min_view_dist = 10.0;
        cfg.sv_fog_dist = 100_000.0;
        assert_eq!(cfg.effective_sv_min_view_dist(), Some(MIN_SERVER_VIEW_DIST));
        assert_eq!(cfg.effective_sv_fog_dist(), Some(MAX_SERVER_FOG_DIST));

        cfg.sv_min_view_dist = 24_000.0;
        cfg.sv_fog_dist = 0.0;
        assert_eq!(cfg.effective_view_distance(16_384.0), 24_000.0);

        cfg.sv_min_view_dist = 2_048.0;
        cfg.sv_fog_dist = 6_000.0;
        assert_eq!(cfg.effective_view_distance(16_384.0), 6_000.0);

        cfg.sv_min_view_dist = f32::NAN;
        cfg.sv_fog_dist = -100.0;
        assert_eq!(cfg.effective_sv_min_view_dist(), None);
        assert_eq!(cfg.effective_sv_fog_dist(), None);
    }

    #[test]
    fn default_sv_max_rate_allows_modern_clients_and_enforces_explicit_caps() {
        use etgold_cvar::InfoString;

        use crate::client::{
            DEFAULT_CLIENT_RATE_BPS, MAX_UNBOUNDED_CLIENT_RATE_BPS, MIN_CLIENT_RATE_BPS,
            parse_client_rate,
        };

        let cfg = ServerConfig::default();
        assert_eq!(DEFAULT_SV_MAX_RATE, 0);
        assert_eq!(cfg.sv_max_rate, DEFAULT_SV_MAX_RATE);

        let clamped = |rate: Option<&str>, cap: u32| {
            let mut info = InfoString::new();
            if let Some(val) = rate {
                info.set("rate", val).unwrap();
            }
            parse_client_rate(&info, cap)
        };

        // Under default `sv_maxRate 0`, clients receive their requested rate up to
        // `MAX_UNBOUNDED_CLIENT_RATE_BPS` (90 KB/s) instead of being clamped to 25 KB/s.
        assert_eq!(clamped(Some("45000"), cfg.sv_max_rate), 45_000);
        assert_eq!(clamped(Some("90000"), cfg.sv_max_rate), 90_000);
        assert_eq!(
            clamped(Some("500000"), cfg.sv_max_rate),
            MAX_UNBOUNDED_CLIENT_RATE_BPS
        );
        assert_eq!(clamped(Some("25000"), cfg.sv_max_rate), 25_000);
        assert_eq!(clamped(None, cfg.sv_max_rate), DEFAULT_CLIENT_RATE_BPS);
        assert_eq!(clamped(Some("10"), cfg.sv_max_rate), MIN_CLIENT_RATE_BPS);

        // Explicit operator caps remain strictly enforced.
        assert_eq!(clamped(Some("45000"), 25_000), 25_000);
        assert_eq!(clamped(Some("90000"), 25_000), 25_000);
        assert_eq!(clamped(Some("15000"), 25_000), 15_000);
        assert_eq!(clamped(Some("45000"), 500), MIN_CLIENT_RATE_BPS);
    }

    #[test]
    fn default_sv_max_rate_sustains_20hz_large_match_snapshots_without_throttling() {
        use std::time::Instant;

        use etgold_cvar::InfoString;

        use crate::client::ServerClient;

        // Simulate the exact 20 Hz (50 ms tick) Netchan fragment-pacing loop from
        // `DedicatedServer::send_client_messages_with_entries` for a 64-bot / 128-player match:
        // a 17 KB initial non-delta burst followed by 1 second of ~1.5 KB (~30 KB/s) delta snaps.
        let simulate_stream = |client_rate: &str, sv_max_rate: u32| -> (u32, u64, u32) {
            let t0 = Instant::now();
            let mut userinfo = InfoString::new();
            userinfo.set("name", "IronValleyPlayer").unwrap();
            userinfo.set("rate", client_rate).unwrap();
            let mut client = ServerClient::new_connected(
                0,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 27961),
                27961,
                0x1234_5678,
                userinfo,
                t0,
            );
            client.update_rate_from_userinfo(sv_max_rate);

            let mut tx_buf = Vec::with_capacity(1400);
            let initial_non_delta = vec![0xA5_u8; 17_000];
            let delta_snap = vec![0x5A_u8; 1_500];

            // Phase 1: initial 17 KB non-delta snapshot burst.
            let mut now = t0;
            client
                .netchan
                .transmit_into(&initial_non_delta, &mut tx_buf)
                .unwrap();
            client.advance_rate_budget(tx_buf.len(), now);
            let mut burst_ms = 0_u64;
            while client.has_unsent_fragments() {
                burst_ms += 50;
                now = t0 + Duration::from_millis(burst_ms);
                let _ = client.poll_next_fragment_into(now, &mut tx_buf);
                assert!(burst_ms <= 5_000, "initial burst stalled unexpectedly");
            }

            // Phase 2: steady-state 1.5 KB delta snapshots over 1 second (20 Hz = 50 ms/tick).
            let phase2_start = now;
            let mut completed_snaps = 0_u32;
            for tick in 0..=20_u64 {
                let tick_now = phase2_start + Duration::from_millis(tick * 50);
                if client.has_unsent_fragments()
                    && client.poll_next_fragment_into(tick_now, &mut tx_buf)
                    && !client.has_unsent_fragments()
                {
                    completed_snaps += 1;
                }
                if !client.has_unsent_fragments() {
                    let fragmented = client
                        .netchan
                        .transmit_into(&delta_snap, &mut tx_buf)
                        .unwrap();
                    client.advance_rate_budget(tx_buf.len(), tick_now);
                    if !fragmented {
                        completed_snaps += 1;
                    }
                }
            }

            (client.rate_bps, burst_ms, completed_snaps)
        };

        let default_cap = ServerConfig::default().sv_max_rate;

        // Default `etgold-client` (`rate 45000`) and Fibre/LAN (`rate 90000`) under default server
        // config finish the 17 KB non-delta burst under the 1000 ms Connection Interrupted
        // threshold and sustain the full 20 Hz delta snapshot stream (~30 KB/s).
        let (rate_45k, burst_45k, snaps_45k) = simulate_stream("45000", default_cap);
        assert_eq!(rate_45k, 45_000);
        assert_eq!(burst_45k, 650);
        assert_eq!(snaps_45k, 20);

        let (rate_90k, burst_90k, snaps_90k) = simulate_stream("90000", default_cap);
        assert_eq!(rate_90k, 90_000);
        assert_eq!(burst_90k, 650);
        assert_eq!(snaps_90k, 20);

        // Explicit operator cap (`sv_maxRate 25000`) is still enforced even if the client asks for
        // `45000`, pacing fragments past the 50 ms tick boundary (1308 B / 25 KB/s = 52 ms).
        let (rate_capped, burst_capped, snaps_capped) = simulate_stream("45000", 25_000);
        assert_eq!(rate_capped, 25_000);
        assert_eq!(burst_capped, 1_300);
        assert_eq!(snaps_capped, 10);
    }
}
