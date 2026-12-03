//! Dedicated server configuration, Classic/Native mode selection (#50), and
//! `sv_etgoldRequiredMessage` validation.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use etgold_net::{EtGoldServerMode, PORT_SERVER, SemVer};
use serde::{Deserialize, Serialize};

/// Stock Classic client ceiling (Protocol 84 `MAX_CLIENTS`).
pub const CLASSIC_MAX_CLIENTS: usize = 64;
/// Stock Classic entity ceiling (Protocol 84 `MAX_GENTITIES`).
pub const CLASSIC_MAX_GENTITIES: usize = 1024;
/// Extended Native client ceiling (large-scale warfare plan §4.3).
pub const NATIVE_MAX_CLIENTS: usize = 128;
/// Extended Native entity ceiling (large-scale warfare plan §4.3).
pub const NATIVE_MAX_GENTITIES: usize = 8192;
/// Highest stock W:ET / ET:Legacy gametype number (`GT_WOLF_MAPVOTE = 6`).
/// Gametypes above this (`>= 7`) are Native-only (ETGold territory modes).
pub const CLASSIC_MAX_GAMETYPE: i32 = 6;

/// Maximum byte/character length for `sv_etgoldRequiredMessage` (connection screen limit, §3.3).
pub const MAX_ETGOLD_REQUIRED_MESSAGE_LEN: usize = 256;

/// Default ASCII-only rejection / disconnect message shown to legacy ET 2.60b and ET:Legacy
/// clients attempting to join an ETGold Native server (156 characters, plan §3.3).
pub const DEFAULT_ETGOLD_REQUIRED_MESSAGE: &str = "This server runs ETGold large-battle mode and needs the free ETGold client. Download it at https://etgold.app - ETGold also plays on every ET:Legacy server.";

/// Default `sv_fps` (server simulation frame rate in Hz).
pub const DEFAULT_SV_FPS: u32 = 20;
/// Default client inactivity timeout (`sv_timeout`, seconds).
pub const DEFAULT_SV_TIMEOUT_SECS: u64 = 240;
/// Default zombie slot hold time (`sv_zombietime`, seconds).
pub const DEFAULT_SV_ZOMBIETIME_SECS: u64 = 2;

/// Describes a map entry's requirements so the server can decide Classic vs Native mode at map
/// load (plan §2, issue #50).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapDescriptor {
    /// Map stem (e.g. `"oasis"`, `"goldrush"`, `"tank_arena"`).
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
    /// `true` if this map enables Native-only drivable vehicles (plan §7b).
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
    /// [`EtGoldServerMode::Classic`] (plan §2, issue #50).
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

/// Validate an optional operator override for `sv_etgoldRequiredMessage` (plan §3.3, issue #50).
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

/// Inspect a configured map rotation for mixed Classic and Native maps (plan §2, issue #50).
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
    /// Maximum entity count (`1024` Classic, up to `8192` Native).
    pub max_entities: usize,
    /// Active gametype (`g_gametype`, default `2` = Objective).
    pub gametype: i32,
    /// Server frame rate (`sv_fps`, default `20` Hz).
    pub sv_fps: u32,
    /// Enforce `sv_pure 1` pak verification.
    pub sv_pure: bool,
    /// Allow client `.pk3` downloads (`sv_allowDownload`).
    pub sv_allow_download: bool,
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
    /// Optional master server hostnames/addresses (`sv_master1..5`).
    pub master_servers: Vec<String>,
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
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT_SERVER),
            hostname: "ETGold Dedicated Server".to_owned(),
            fs_basepath: PathBuf::new(),
            fs_homepath: PathBuf::new(),
            fs_game: "etmain".to_owned(),
            fs_basegame: None,
            max_clients: 32,
            max_entities: CLASSIC_MAX_GENTITIES,
            gametype: 2,
            sv_fps: DEFAULT_SV_FPS,
            sv_pure: true,
            sv_allow_download: true,
            sv_www_download: false,
            sv_www_base_url: String::new(),
            sv_www_dl_disconnected: false,
            sv_www_fallback_url: String::new(),
            rcon_password: String::new(),
            master_servers: Vec::new(),
            etgold_required_message_override: None,
            etgold_min_version: None,
            map_rotation: Vec::new(),
            client_timeout: Duration::from_secs(DEFAULT_SV_TIMEOUT_SECS),
            zombie_timeout: Duration::from_secs(DEFAULT_SV_ZOMBIETIME_SECS),
            advertise_etgold_info: true,
        }
    }
}

impl ServerConfig {
    /// Resolve the validated `sv_etgoldRequiredMessage`, logging a startup warning if an invalid
    /// operator override fell back to [`DEFAULT_ETGOLD_REQUIRED_MESSAGE`].
    #[must_use]
    pub fn resolved_etgold_required_message(&self) -> (String, Option<String>) {
        validate_etgold_required_message(self.etgold_required_message_override.as_deref())
    }

    /// Return the frame interval corresponding to [`Self::sv_fps`] (clamped to `1..=125` Hz).
    #[must_use]
    pub fn frame_duration(&self) -> Duration {
        let fps = self.sv_fps.clamp(1, 125);
        Duration::from_millis((1000 / u64::from(fps)).max(1))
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

        let egw = MapDescriptor::native_world("tank_arena");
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
            MapDescriptor::native_world("tank_arena"),
            MapDescriptor::native_world("frontline_valley"),
        ];
        assert!(check_mixed_map_rotation(&native_only).is_none());

        let mixed = vec![
            MapDescriptor::classic("oasis"),
            MapDescriptor::native_world("tank_arena"),
        ];
        let warning = check_mixed_map_rotation(&mixed).expect("mixed rotation should warn");
        assert!(warning.contains("oasis"));
        assert!(warning.contains("tank_arena"));
    }
}
