//! `CS_SYSTEMINFO` application (`CL_SystemInfoChanged` in ET:Legacy `src/client/cl_parse.c`)
//! and the client-generated userinfo keys `cg_uinfo` (`CG_setClientFlags`, `cgame/cg_main.c`),
//! `etVersion` (`cl_cvars.c`), `etlegacy/etlegacy@9a1318e`, and `etgold` (ETGold capability
//! handshake).
//!
//! The server's systeminfo may only set cvars flagged `SYSTEMINFO` or `SERVER_CREATED` (plus
//! the engine allowlist `g_synchronousClients`, `pmove_fixed`, `pmove_msec`); unknown keys
//! become `SERVER_CREATED | ROM` cvars and `PROTECTED` cvars are never touched. Unlike
//! ET:Legacy, player-created (`USER_CREATED`) cvars are off limits too: they are the player's
//! `vstr` aliases (`bind x "vstr nextrot"`), so a server rewriting them could run arbitrary
//! console commands with local trust the next time the key is pressed.
//! `sv_cheats 0` locks every `CHEAT` cvar back to its default.

use std::collections::BTreeSet;
use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

use etgold_cvar::{CvarError, CvarFlags, CvarRegistry, InfoString};
use serde::{Deserialize, Serialize};

use crate::protocol::ProtocolProfile;

/// `CS_SYSTEMINFO` configstring index.
pub const CS_SYSTEMINFO: u16 = 1;
/// ET:Legacy `CS_SVCVAR` configstring index (`sv_cvar` restrictions).
pub const CS_SVCVAR: u16 = 41;
/// Engine cvars a server may set even though they are not `SYSTEMINFO` cvars.
pub const SERVER_SETTABLE_CVARS: [&str; 3] = ["g_synchronousClients", "pmove_fixed", "pmove_msec"];
/// Default server tick rate (`sv_fps`, 20 Hz).
pub const DEFAULT_SV_FPS: i32 = 20;

/// `etVersion` userinfo value. Servers parse it with `Com_ParseUA`, so it must start with the
/// ET:Legacy product label for the client to be treated as authentication aware.
pub const ET_VERSION: &str = "ET Legacy v2.83.2 linux-x86_64";

/// Userinfo key sent by ETGold clients (`<semver> <capability-hex>`). Legacy ET 2.60b and
/// ET:Legacy servers ignore unknown userinfo keys.
pub const ETGOLD_USERINFO_KEY: &str = "etgold";
/// `CS_SYSTEMINFO` key advertised by ETGold servers to select the wire [`ProtocolProfile`]
/// (`"native"` -> [`ProtocolProfile::EtGoldNative`], `"classic"` -> [`ProtocolProfile::EtLegacy`]).
pub const ETGOLD_PROFILE_KEY: &str = "etgold_profile";
/// `CS_SYSTEMINFO` key for the server-enforced minimum view / gameplay-occluder distance in Quake
/// units.
pub const SV_MIN_VIEW_DIST_KEY: &str = "sv_minViewDist";
/// `CS_SYSTEMINFO` key for the server-enforced maximum fog visibility distance in Quake units.
pub const SV_FOG_DIST_KEY: &str = "sv_fogDist";
/// `CS_SYSTEMINFO` key carrying the space-separated list of discoverable maps (`.egw` and `.bsp`)
/// hosted by an ETGold server so clients can list and vote for maps they have not downloaded yet.
pub const SV_ETGOLD_MAPS_KEY: &str = "sv_etgoldMaps";
/// Maximum byte length of [`SV_ETGOLD_MAPS_KEY`] in `CS_SYSTEMINFO`.
pub const MAX_SV_ETGOLD_MAPS_LEN: usize = 1024;
/// Lower bound (Quake units) accepted for [`SV_MIN_VIEW_DIST_KEY`].
pub const MIN_SERVER_VIEW_DIST: f32 = 256.0;
/// Upper bound (Quake units) accepted for [`SV_MIN_VIEW_DIST_KEY`] (matches `.egw` hard bound).
pub const MAX_SERVER_VIEW_DIST: f32 = 65_536.0;
/// Lower bound (Quake units) accepted for [`SV_FOG_DIST_KEY`].
pub const MIN_SERVER_FOG_DIST: f32 = 256.0;
/// Upper bound (Quake units) accepted for [`SV_FOG_DIST_KEY`] (matches `.egw` hard bound).
pub const MAX_SERVER_FOG_DIST: f32 = 65_536.0;
/// Semantic version string of this ETGold build (workspace crate version).
pub const ETGOLD_CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Maximum accepted byte length of an untrusted semantic version string (`u32.u32.u32`).
pub const MAX_SEMVER_LEN: usize = 32;
/// Maximum accepted byte length of an untrusted `etgold` userinfo value (`<semver> <hex>`).
pub const MAX_ETGOLD_USERINFO_LEN: usize = 48;

/// Bitflags advertised by ETGold clients in the `etgold` userinfo key (`<semver> <hex>`).
///
/// Unknown higher bits are preserved on parse ([`Self::from_bits_retain`]) so older servers
/// remain forward-compatible with newer clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EtGoldCapabilities(u32);

impl EtGoldCapabilities {
    /// `.etgfx` enhanced visual asset pack support.
    pub const ETGFX: Self = Self(1 << 0);
    /// `ProtocolProfile::EtGoldNative` extended wire profile (128 clients, 8192 entities).
    pub const NATIVE_PROTOCOL: Self = Self(1 << 1);
    /// ETGold World (`.egw`) large-map format support.
    pub const ETGOLD_WORLD: Self = Self(1 << 2);
    /// Territory capture / adjacency lattice HUD support.
    pub const TERRITORY_HUD: Self = Self(1 << 3);

    /// Mask of all capability bits defined in this release.
    pub const KNOWN_MASK: Self = Self(
        Self::ETGFX.0 | Self::NATIVE_PROTOCOL.0 | Self::ETGOLD_WORLD.0 | Self::TERRITORY_HUD.0,
    );

    /// Capabilities implemented and advertised by this client build.
    ///
    /// Includes [`Self::NATIVE_PROTOCOL`]: Native-mode `etgold-ded` servers reject clients without
    /// it, and Classic-mode servers keep every ETGold client on the classic wire profile anyway.
    pub const CLIENT_CAPABILITIES: Self = Self(Self::ETGFX.0 | Self::NATIVE_PROTOCOL.0);

    /// Empty capability set (`0`).
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Raw capability bitmask.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Wraps `bits`, preserving any unknown future capability bits.
    #[must_use]
    pub const fn from_bits_retain(bits: u32) -> Self {
        Self(bits)
    }

    /// Wraps `bits`, dropping any bits not in [`Self::KNOWN_MASK`].
    #[must_use]
    pub const fn from_bits_truncate(bits: u32) -> Self {
        Self(bits & Self::KNOWN_MASK.0)
    }

    /// Returns `true` when no capability bits are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every bit set in `other` is also set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` when `self` and `other` share at least one set bit.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Bitwise union (`self | other`).
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Bitwise intersection (`self & other`).
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl BitOr for EtGoldCapabilities {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for EtGoldCapabilities {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for EtGoldCapabilities {
    type Output = Self;

    fn bitand(self, rhs: Self) -> Self::Output {
        self.intersection(rhs)
    }
}

impl BitAndAssign for EtGoldCapabilities {
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl fmt::LowerHex for EtGoldCapabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, f)
    }
}

impl fmt::UpperHex for EtGoldCapabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::UpperHex::fmt(&self.0, f)
    }
}

/// Bounded `MAJOR.MINOR.PATCH` semantic version parsed from untrusted network strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SemVer {
    /// Major version component.
    pub major: u32,
    /// Minor version component.
    pub minor: u32,
    /// Patch version component.
    pub patch: u32,
}

impl SemVer {
    /// Constructs a [`SemVer`] from numeric components.
    #[must_use]
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parses a strict `MAJOR.MINOR.PATCH` (or `vMAJOR.MINOR.PATCH`) string.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        parse_semver(text)
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Parses a bounded `MAJOR.MINOR.PATCH` (or `vMAJOR.MINOR.PATCH`) semantic version string.
///
/// Rejects empty, overlong (> [`MAX_SEMVER_LEN`]), leading-zero (`01`), pre-release, build
/// metadata, or non-ASCII-digit components.
#[must_use]
pub fn parse_semver(text: &str) -> Option<SemVer> {
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_SEMVER_LEN {
        return None;
    }
    let text = text.strip_prefix('v').unwrap_or(text);
    let mut parts = text.split('.').map(|part| {
        let canonical = !part.is_empty()
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part == "0" || !part.starts_with('0'));
        canonical.then(|| part.parse::<u32>().ok()).flatten()
    });
    let version = SemVer {
        major: parts.next()??,
        minor: parts.next()??,
        patch: parts.next()??,
    };
    parts.next().is_none().then_some(version)
}

/// Parsed semantic version of this running ETGold build ([`ETGOLD_CLIENT_VERSION`]).
#[must_use]
pub fn current_client_semver() -> Option<SemVer> {
    parse_semver(ETGOLD_CLIENT_VERSION)
}

/// Returns `true` when both `client_ver` and `min_ver` parse as [`SemVer`] and
/// `client_ver >= min_ver`.
#[must_use]
pub fn is_client_compatible(client_ver: &str, min_ver: &str) -> bool {
    matches!(
        (parse_semver(client_ver), parse_semver(min_ver)),
        (Some(client), Some(min)) if client >= min
    )
}

/// Returns `true` when `client_ver` meets an optional `etgold_min` requirement (`None` means no
/// minimum version constraint).
#[must_use]
pub const fn satisfies_etgold_min(client_ver: SemVer, etgold_min: Option<SemVer>) -> bool {
    match etgold_min {
        Some(min) => {
            client_ver.major > min.major
                || (client_ver.major == min.major
                    && (client_ver.minor > min.minor
                        || (client_ver.minor == min.minor && client_ver.patch >= min.patch)))
        }
        None => true,
    }
}

/// Parsed value of the client `etgold` userinfo key (`<semver> <capability-hex>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EtGoldUserInfo {
    /// Client semantic version.
    pub version: SemVer,
    /// Client advertised capability bitflags.
    pub capabilities: EtGoldCapabilities,
}

impl EtGoldUserInfo {
    /// Formats this capability handshake payload as `"<semver> <lowercase-hex>"`.
    #[must_use]
    pub fn to_userinfo_value(self) -> String {
        format!("{} {:x}", self.version, self.capabilities)
    }
}

/// Formats an `etgold` userinfo value as compact `"<semver> <lowercase-hex>"` (no `0x` prefix).
#[must_use]
pub fn format_etgold_userinfo(version: &str, capabilities: EtGoldCapabilities) -> String {
    format!("{version} {capabilities:x}")
}

/// Compact `etgold` userinfo value for this client build (`"<CARGO_PKG_VERSION> <hex>"`).
#[must_use]
pub fn client_etgold_userinfo() -> String {
    format_etgold_userinfo(
        ETGOLD_CLIENT_VERSION,
        EtGoldCapabilities::CLIENT_CAPABILITIES,
    )
}

/// Parses an untrusted `etgold` userinfo value (`"<semver> <capability-hex>"`).
///
/// Enforces a length cap ([`MAX_ETGOLD_USERINFO_LEN`]), requires exactly two whitespace-separated
/// tokens, parses the first as [`SemVer`], and parses the second as 1..=8 ASCII hex digits
/// without a `0x` prefix.
#[must_use]
pub fn parse_etgold_userinfo(value: &str) -> Option<EtGoldUserInfo> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ETGOLD_USERINFO_LEN {
        return None;
    }
    let mut tokens = trimmed.split_ascii_whitespace();
    let ver_str = tokens.next()?;
    let hex_str = tokens.next()?;
    if tokens.next().is_some() {
        return None;
    }
    let version = parse_semver(ver_str)?;
    if hex_str.is_empty()
        || hex_str.len() > 8
        || !hex_str.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let bits = u32::from_str_radix(hex_str, 16).ok()?;
    Some(EtGoldUserInfo {
        version,
        capabilities: EtGoldCapabilities::from_bits_retain(bits),
    })
}

/// Extracts and parses the [`ETGOLD_USERINFO_KEY`] (`etgold`) key from a client userinfo
/// [`InfoString`].
#[must_use]
pub fn parse_userinfo_etgold(info: &InfoString) -> Option<EtGoldUserInfo> {
    info.get(ETGOLD_USERINFO_KEY)
        .and_then(parse_etgold_userinfo)
}

/// Parses the [`ETGOLD_PROFILE_KEY`] (`etgold_profile`) key from a `CS_SYSTEMINFO` [`InfoString`].
///
/// - `"native"` (case-insensitive, trimmed) -> `Some(ProtocolProfile::EtGoldNative)`
/// - `"classic"` (case-insensitive, trimmed) -> `Some(ProtocolProfile::EtLegacy)`
/// - Absent or unrecognized value -> `None`
#[must_use]
pub fn parse_systeminfo_profile(sys: &InfoString) -> Option<ProtocolProfile> {
    let raw = sys.get(ETGOLD_PROFILE_KEY)?.trim();
    if raw.eq_ignore_ascii_case("native") {
        Some(ProtocolProfile::EtGoldNative)
    } else if raw.eq_ignore_ascii_case("classic") {
        Some(ProtocolProfile::EtLegacy)
    } else {
        None
    }
}

fn sanitize_systeminfo_map_stem(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

/// Encodes a server's discoverable `.egw` and `.bsp` map stems into the bounded space-separated
/// [`SV_ETGOLD_MAPS_KEY`] string. `.egw` maps are emitted first if the list must be truncated at
/// [`MAX_SV_ETGOLD_MAPS_LEN`] so large ETGold worlds remain votable on servers with many `.bsp`
/// maps.
#[must_use]
pub fn format_systeminfo_maps<S: AsRef<str>>(egw_maps: &[S], bsp_maps: &[S]) -> String {
    let egw_set: BTreeSet<String> = egw_maps
        .iter()
        .filter_map(|m| sanitize_systeminfo_map_stem(m.as_ref()))
        .collect();
    let bsp_set: BTreeSet<String> = bsp_maps
        .iter()
        .filter_map(|m| sanitize_systeminfo_map_stem(m.as_ref()))
        .filter(|m| !egw_set.contains(m))
        .collect();

    let mut chosen = Vec::with_capacity(egw_set.len() + bsp_set.len());
    let mut used_bytes = 0usize;
    for map in egw_set.into_iter().chain(bsp_set) {
        let extra = if chosen.is_empty() {
            map.len()
        } else {
            map.len() + 1
        };
        if used_bytes + extra > MAX_SV_ETGOLD_MAPS_LEN {
            break;
        }
        used_bytes += extra;
        chosen.push(map);
    }
    chosen.sort();
    chosen.join(" ")
}

/// Parses and sanitizes the server-advertised votable map list from [`SV_ETGOLD_MAPS_KEY`] in
/// `CS_SYSTEMINFO`.
#[must_use]
pub fn parse_systeminfo_maps(sys: &InfoString) -> Vec<String> {
    let Some(raw) = sys.get(SV_ETGOLD_MAPS_KEY) else {
        return Vec::new();
    };
    let mut maps: BTreeSet<String> = BTreeSet::new();
    for token in raw.split_whitespace().take(256) {
        if let Some(stem) = sanitize_systeminfo_map_stem(token) {
            maps.insert(stem);
        }
    }
    maps.into_iter().collect()
}

/// Server-enforced visibility and fog fairness bounds parsed from `CS_SYSTEMINFO`
/// ([`SV_MIN_VIEW_DIST_KEY`] / [`SV_FOG_DIST_KEY`]).
///
/// - `min_view_dist`: minimum distance (Quake units) at which gameplay occluders and players must
///   remain visible on every hardware tier so `Low` settings never reveal more or cull players
///   unfairly.
/// - `fog_dist`: maximum opaque fog horizon (Quake units); client graphics settings may never see
///   farther than this distance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerViewLimits {
    /// Server-enforced minimum view / occluder distance in Quake units (`sv_minViewDist`).
    pub min_view_dist: Option<f32>,
    /// Server-enforced maximum fog visibility distance in Quake units (`sv_fogDist`).
    pub fog_dist: Option<f32>,
}

impl ServerViewLimits {
    /// Returns `true` when neither `min_view_dist` nor `fog_dist` is enforced.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.min_view_dist.is_none() && self.fog_dist.is_none()
    }
}

/// Parses a bounded positive finite distance from an untrusted info string value.
///
/// Returns `None` for absent, empty, overlong (> 24 bytes), non-finite, zero, or negative values;
/// clamps valid positive values into `[min, max]`.
fn parse_bounded_dist(info: &InfoString, key: &str, min: f32, max: f32) -> Option<f32> {
    let raw = info.get(key)?.trim();
    if raw.is_empty() || raw.len() > 24 {
        return None;
    }
    let val = raw.parse::<f32>().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    Some(val.clamp(min, max))
}

/// Extracts server-enforced [`ServerViewLimits`] (`sv_minViewDist`, `sv_fogDist`) from a
/// `CS_SYSTEMINFO` [`InfoString`].
#[must_use]
pub fn parse_systeminfo_view_limits(sys: &InfoString) -> ServerViewLimits {
    ServerViewLimits {
        min_view_dist: parse_bounded_dist(
            sys,
            SV_MIN_VIEW_DIST_KEY,
            MIN_SERVER_VIEW_DIST,
            MAX_SERVER_VIEW_DIST,
        ),
        fog_dist: parse_bounded_dist(
            sys,
            SV_FOG_DIST_KEY,
            MIN_SERVER_FOG_DIST,
            MAX_SERVER_FOG_DIST,
        ),
    }
}

/// Client flag bit in `cg_uinfo` (`bg_public.h`): automatic weapon reload.
pub const CGF_AUTORELOAD: i32 = 0x01;
/// Client flag bit in `cg_uinfo`: dump end-of-round stats.
pub const CGF_STATSDUMP: i32 = 0x02;
/// Client flag bit in `cg_uinfo`: automatically pick up items.
pub const CGF_AUTOACTIVATE: i32 = 0x04;
/// Client flag bit in `cg_uinfo`: client-side item pickup prediction.
pub const CGF_PREDICTITEMS: i32 = 0x08;
/// Client flag bit in `cg_uinfo`: lean while holding `+activate`.
pub const CGF_ACTIVATELEAN: i32 = 0x10;
/// `cg_autoAction` bit: dump stats at intermission (`AA_STATSDUMP`).
pub const AA_STATSDUMP: i32 = 0x04;

/// Result of applying a systeminfo string.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemInfoChange {
    /// `sv_serverid`.
    pub server_id: i32,
    /// `sv_fps` (`DEFAULT_SV_FPS` when absent).
    pub sv_fps: i32,
    /// `sv_cheats != 0` (`cl_connectedToCheatServer`).
    pub cheats: bool,
    /// `sv_pure != 0` (`cl_connectedToPureServer`).
    pub pure: bool,
    /// Validated server `fs_game`; empty for the base game (`FS_ConditionalRestart` target).
    pub fs_game: String,
    /// `pmove_fixed` sent by the server.
    pub pmove_fixed: Option<bool>,
    /// `pmove_msec` sent by the server (clamped `8..=33`).
    pub pmove_msec: Option<i32>,
    /// `g_synchronousClients` sent by the server.
    pub synchronous_clients: Option<bool>,
    /// Server-enforced visibility and fog bounds (`sv_minViewDist`, `sv_fogDist`).
    pub view_limits: ServerViewLimits,
    /// Cvars written.
    pub applied: Vec<String>,
    /// Keys the server was not allowed to set (or invalid `fs_game` values).
    pub rejected: Vec<String>,
}

/// C `atoi` on an info value (`0` when absent).
fn info_i32(info: &InfoString, key: &str) -> i32 {
    let s = info.get(key).unwrap_or_default().trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        v = (v * 10 + i64::from(b - b'0')).min(i64::from(i32::MAX));
    }
    (if neg { -v } else { v }) as i32
}

/// `FS_InvalidGameDir`: `.`/`..` or a path with separators, hardened against anything else
/// that could escape or alias the homepath when the value is used as a directory name: drive /
/// stream separators (`:`), leading/trailing `.` (Windows `etmain.` aliasing), embedded `..`,
/// Windows reserved device names, ETGold internal homepath directories, NUL/control bytes,
/// whitespace, and Windows-forbidden characters. The empty string (base game) is valid.
#[must_use]
pub fn invalid_game_dir(dir: &str) -> bool {
    if dir.is_empty() {
        return false;
    }
    if dir.len() > 64
        || dir.starts_with('.')
        || dir.ends_with('.')
        || dir.contains("..")
        || dir.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || dir.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return true;
    }
    let stem = dir.split('.').next().unwrap_or(dir);
    let is_windows_device = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    let is_internal_dir = matches!(
        dir.to_ascii_lowercase().as_str(),
        "dlcache" | "etgold-packs" | "etgold-cache" | "cache" | "screenshots" | "videos" | "crash"
    );
    is_windows_device || is_internal_dir
}

/// `CL_SystemInfoChanged`: applies `system_info` (`CS_SYSTEMINFO`) to `cvars`.
pub fn apply_system_info(cvars: &mut CvarRegistry, system_info: &str) -> SystemInfoChange {
    let info = InfoString::parse(system_info);
    let sv_fps = info_i32(&info, "sv_fps");
    let mut change = SystemInfoChange {
        server_id: info_i32(&info, "sv_serverid"),
        // Zero or negative rates would break snapshot timing: fall back to the default.
        sv_fps: if sv_fps <= 0 { DEFAULT_SV_FPS } else { sv_fps },
        cheats: info_i32(&info, "sv_cheats") != 0,
        pure: info_i32(&info, "sv_pure") != 0,
        view_limits: parse_systeminfo_view_limits(&info),
        ..SystemInfoChange::default()
    };
    // `Cvar_SetCheatState` (and `cl_connectedToCheatServer` unlocking CHEAT cvars).
    cvars.set_cheats_enabled(change.cheats);

    for (key, value) in info.iter() {
        if key.eq_ignore_ascii_case("fs_game") {
            if invalid_game_dir(value) {
                tracing::warn!(value, "server sent invalid fs_game value");
                change.rejected.push(key.to_owned());
                continue;
            }
            value.clone_into(&mut change.fs_game);
        }
        let result: Result<(), CvarError> = match cvars.get(key).map(|c| c.flags()) {
            None => cvars
                .register(key, value, CvarFlags::SERVER_CREATED | CvarFlags::ROM)
                .map(|_| ()),
            Some(flags) => {
                // Not `USER_CREATED`: see the module docs (server-written `vstr` aliases).
                let settable = CvarFlags::SYSTEMINFO | CvarFlags::SERVER_CREATED;
                if flags.intersects(settable)
                    || SERVER_SETTABLE_CVARS
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(key))
                    || key.eq_ignore_ascii_case(SV_MIN_VIEW_DIST_KEY)
                    || key.eq_ignore_ascii_case(SV_FOG_DIST_KEY)
                    || key.eq_ignore_ascii_case(SV_ETGOLD_MAPS_KEY)
                {
                    cvars.set_safe(key, value).map(|_| ())
                } else {
                    Err(CvarError::ServerNotAllowed(key.to_owned()))
                }
            }
        };
        match result {
            Ok(()) => change.applied.push(key.to_owned()),
            Err(err) => {
                tracing::debug!(%err, key, value, "server is not allowed to set cvar");
                change.rejected.push(key.to_owned());
            }
        }
    }

    if info.get("pmove_fixed").is_some() {
        change.pmove_fixed = Some(info_i32(&info, "pmove_fixed") != 0);
    }
    if info.get("pmove_msec").is_some() {
        change.pmove_msec = Some(info_i32(&info, "pmove_msec").clamp(8, 33));
    }
    if info.get("g_synchronousClients").is_some() {
        change.synchronous_clients = Some(info_i32(&info, "g_synchronousClients") != 0);
    }
    change
}

/// `CG_setClientFlags`: `cg_uinfo` = `"<client flags> <cl_timeNudge> <cl_maxpackets>"`.
#[must_use]
pub fn client_uinfo(cvars: &CvarRegistry) -> String {
    let int = |name: &str, default: i32| cvars.get_i32(name).unwrap_or(default);
    let mut flags = 0;
    if int("cg_autoReload", 1) > 0 {
        flags |= CGF_AUTORELOAD;
    }
    if int("cg_autoAction", 0) & AA_STATSDUMP != 0 {
        flags |= CGF_STATSDUMP;
    }
    if int("cg_autoactivate", 1) > 0 {
        flags |= CGF_AUTOACTIVATE;
    }
    if int("cg_predictItems", 1) > 0 {
        flags |= CGF_PREDICTITEMS;
    }
    if int("cg_activateLean", 0) > 0 {
        flags |= CGF_ACTIVATELEAN;
    }
    format!(
        "{flags} {} {}",
        int("cl_timeNudge", 0),
        int("cl_maxpackets", 125)
    )
}

/// Registers `etVersion`, `etgold`, and `cg_uinfo` (`USERINFO | ROM`) and refreshes `cg_uinfo`
/// from the current cvars. Returns `true` when a generated userinfo cvar changed (a `userinfo`
/// update is due).
pub fn sync_userinfo_cvars(cvars: &mut CvarRegistry) -> bool {
    let rom_info = CvarFlags::USERINFO | CvarFlags::ROM;
    if !cvars.contains("etVersion") {
        let _ = cvars.register("etVersion", ET_VERSION, rom_info);
    }
    let etgold = client_etgold_userinfo();
    let mut changed = false;
    if !cvars.contains(ETGOLD_USERINFO_KEY) {
        let _ = cvars.register(ETGOLD_USERINFO_KEY, &etgold, rom_info);
    } else if cvars.get_str(ETGOLD_USERINFO_KEY) != Some(etgold.as_str()) {
        changed |= cvars.force_set(ETGOLD_USERINFO_KEY, &etgold).is_ok();
    }
    if !cvars.contains("cg_uinfo") {
        let _ = cvars.register("cg_uinfo", "0", rom_info);
    }
    let uinfo = client_uinfo(cvars);
    if cvars.get_str("cg_uinfo") != Some(uinfo.as_str()) {
        changed |= cvars.force_set("cg_uinfo", &uinfo).is_ok();
    }
    changed
}

#[cfg(test)]
mod tests;
