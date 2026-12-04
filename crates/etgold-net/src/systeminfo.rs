//! `CS_SYSTEMINFO` application (`CL_SystemInfoChanged` in ET:Legacy `src/client/cl_parse.c`)
//! and the client-generated userinfo keys `cg_uinfo` (`CG_setClientFlags`, `cgame/cg_main.c`),
//! `etVersion` (`cl_cvars.c`), `etlegacy/etlegacy@9a1318e`, and `etgold` (ETGold capability
//! handshake).
//!
//! The server's systeminfo may only set cvars flagged `SYSTEMINFO`, `SERVER_CREATED` or
//! `USER_CREATED` (plus the engine allowlist `g_synchronousClients`, `pmove_fixed`,
//! `pmove_msec`); unknown keys become `SERVER_CREATED | ROM` cvars and `PROTECTED` cvars are
//! never touched. `sv_cheats 0` locks every `CHEAT` cvar back to its default.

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
/// `DEFAULT_SV_FPS`.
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
/// units (plan §6.2 fairness rule, #54).
pub const SV_MIN_VIEW_DIST_KEY: &str = "sv_minViewDist";
/// `CS_SYSTEMINFO` key for the server-enforced maximum fog visibility distance in Quake units
/// (plan §6.2 fairness rule, #54).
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
/// ([`SV_MIN_VIEW_DIST_KEY`] / [`SV_FOG_DIST_KEY`]; plan §6.2, #54).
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
/// `CS_SYSTEMINFO` [`InfoString`] (#54).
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

/// Client flag bits in `cg_uinfo` (`CGF_*`, `bg_public.h`).
pub const CGF_AUTORELOAD: i32 = 0x01;
/// `CGF_STATSDUMP`.
pub const CGF_STATSDUMP: i32 = 0x02;
/// `CGF_AUTOACTIVATE`.
pub const CGF_AUTOACTIVATE: i32 = 0x04;
/// `CGF_PREDICTITEMS`.
pub const CGF_PREDICTITEMS: i32 = 0x08;
/// `CGF_ACTIVATELEAN`.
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
    /// Server-enforced visibility and fog bounds (`sv_minViewDist`, `sv_fogDist`, #54).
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
/// stream separators (`:`), embedded `..`, NUL and other control bytes, and whitespace.
/// The empty string (base game) is valid.
#[must_use]
pub fn invalid_game_dir(dir: &str) -> bool {
    dir == "."
        || dir == ".."
        || dir.contains("..")
        || dir.contains(['/', '\\', ':'])
        || dir.chars().any(|c| c.is_control() || c.is_whitespace())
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
                let settable =
                    CvarFlags::SYSTEMINFO | CvarFlags::SERVER_CREATED | CvarFlags::USER_CREATED;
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
mod tests {
    use super::*;
    use crate::agent::{UA_COMPAT_AUTH, UserAgent};

    fn client_cvars() -> CvarRegistry {
        let mut cvars = CvarRegistry::new();
        cvars
            .register("r_wireframe", "0", CvarFlags::CHEAT)
            .unwrap();
        cvars
            .register("cl_maxpackets", "125", CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register(
                "auth_server",
                "x",
                CvarFlags::PROTECTED | CvarFlags::SYSTEMINFO,
            )
            .unwrap();
        cvars
            .register("sv_pure", "0", CvarFlags::SYSTEMINFO)
            .unwrap();
        cvars
            .register("pmove_fixed", "0", CvarFlags::empty())
            .unwrap();
        cvars
    }

    #[test]
    fn systeminfo_locks_cheats_and_applies_only_allowed_cvars() {
        let mut cvars = client_cvars();
        cvars.set_cheats_enabled(true);
        cvars.set("r_wireframe", "1").unwrap();

        let change = apply_system_info(
            &mut cvars,
            r"\sv_serverid\4242\sv_cheats\0\sv_pure\1\pmove_fixed\1\pmove_msec\8\cl_maxpackets\15\auth_server\evil\fs_game\legacy\sv_custom\yes",
        );
        assert_eq!(change.server_id, 4242);
        assert_eq!(change.sv_fps, DEFAULT_SV_FPS);
        assert!(!change.cheats && change.pure);
        assert_eq!(change.pmove_fixed, Some(true));
        assert_eq!(change.pmove_msec, Some(8));
        assert_eq!(change.fs_game, "legacy");

        // sv_cheats 0: CHEAT cvars reset and locked.
        assert_eq!(cvars.get_str("r_wireframe"), Some("0"));
        assert!(cvars.set("r_wireframe", "1").is_err());
        // Allowlisted engine cvar and SYSTEMINFO cvar.
        assert_eq!(cvars.get_str("pmove_fixed"), Some("1"));
        assert_eq!(cvars.get_str("sv_pure"), Some("1"));
        // Unknown key: SERVER_CREATED | ROM.
        let custom = cvars.get("sv_custom").unwrap();
        assert!(
            custom
                .flags()
                .contains(CvarFlags::SERVER_CREATED | CvarFlags::ROM)
        );
        // Not allowed: plain user cvar and PROTECTED cvar.
        assert_eq!(cvars.get_str("cl_maxpackets"), Some("125"));
        assert_eq!(cvars.get_str("auth_server"), Some("x"));
        assert!(change.rejected.iter().any(|k| k == "cl_maxpackets"));
        assert!(change.rejected.iter().any(|k| k == "auth_server"));

        // sv_cheats 1 unlocks them again.
        let change = apply_system_info(&mut cvars, r"\sv_cheats\1\sv_fps\40");
        assert!(change.cheats);
        assert_eq!(change.sv_fps, 40);
        assert!(cvars.set("r_wireframe", "1").is_ok());
    }

    #[test]
    fn invalid_fs_game_is_rejected() {
        let mut cvars = client_cvars();
        let change = apply_system_info(&mut cvars, r"\fs_game\..\sv_cheats\0");
        assert_eq!(change.fs_game, "");
        assert!(change.rejected.iter().any(|k| k == "fs_game"));
        assert!(invalid_game_dir("a/b") && invalid_game_dir(".") && !invalid_game_dir("etpro"));
        for bad in [
            "c:", "C:etmain", "a..b", "...", "et\0main", "et main", "tab\t", "\n",
        ] {
            assert!(invalid_game_dir(bad), "{bad:?}");
        }
        for good in ["", "legacy", "n!tmod"] {
            assert!(!invalid_game_dir(good), "{good:?}");
        }
    }

    #[test]
    fn non_positive_sv_fps_falls_back_to_default() {
        let mut cvars = client_cvars();
        assert_eq!(
            apply_system_info(&mut cvars, r"\sv_fps\-20").sv_fps,
            DEFAULT_SV_FPS
        );
        assert_eq!(
            apply_system_info(&mut cvars, r"\sv_fps\0").sv_fps,
            DEFAULT_SV_FPS
        );
    }

    #[test]
    fn cg_uinfo_follows_cvars_and_et_version_is_auth_aware() {
        let mut cvars = CvarRegistry::new();
        assert!(sync_userinfo_cvars(&mut cvars));
        assert_eq!(cvars.get_str("cg_uinfo"), Some("13 0 125"));
        assert!(!sync_userinfo_cvars(&mut cvars), "unchanged");
        let flags = cvars.get("cg_uinfo").unwrap().flags();
        assert!(flags.contains(CvarFlags::USERINFO | CvarFlags::ROM));

        cvars.set("cl_maxpackets", "60").unwrap();
        cvars.set("cl_timeNudge", "-10").unwrap();
        cvars.set("cg_autoAction", "4").unwrap();
        cvars.set("cg_activateLean", "1").unwrap();
        assert!(sync_userinfo_cvars(&mut cvars));
        assert_eq!(cvars.get_str("cg_uinfo"), Some("31 -10 60"));

        let ua = UserAgent::parse(cvars.get_str("etVersion").unwrap());
        assert_eq!(ua.compatible & UA_COMPAT_AUTH, UA_COMPAT_AUTH);
        assert_eq!(cvars.get_str("etVersion"), Some(ET_VERSION));
        assert!(cvars.userinfo_string().get("etVersion").is_some());

        // `etgold` capability handshake cvar is registered USERINFO | ROM alongside `etVersion`.
        let etgold_flags = cvars.get(ETGOLD_USERINFO_KEY).unwrap().flags();
        assert!(etgold_flags.contains(CvarFlags::USERINFO | CvarFlags::ROM));
        assert!(cvars.set(ETGOLD_USERINFO_KEY, "9.9.9 ff").is_err());
        let userinfo = cvars.userinfo_string();
        assert_eq!(
            userinfo.get(ETGOLD_USERINFO_KEY),
            Some(client_etgold_userinfo().as_str())
        );
        let parsed = parse_userinfo_etgold(&userinfo).expect("valid etgold userinfo");
        assert_eq!(parsed.version, current_client_semver().unwrap());
        assert_eq!(parsed.capabilities, EtGoldCapabilities::CLIENT_CAPABILITIES);
    }

    #[test]
    fn etgold_capabilities_bitflags_and_unknown_bit_retention() {
        let mut caps = EtGoldCapabilities::empty();
        assert!(caps.is_empty());
        caps |= EtGoldCapabilities::ETGFX | EtGoldCapabilities::NATIVE_PROTOCOL;
        assert!(caps.contains(EtGoldCapabilities::ETGFX));
        assert!(caps.contains(EtGoldCapabilities::NATIVE_PROTOCOL));
        assert!(!caps.contains(EtGoldCapabilities::ETGOLD_WORLD));
        assert!(caps.intersects(EtGoldCapabilities::ETGFX | EtGoldCapabilities::TERRITORY_HUD));
        assert_eq!(caps.bits(), 0x3);
        assert_eq!(format!("{caps:x}"), "3");

        caps &= EtGoldCapabilities::NATIVE_PROTOCOL;
        assert_eq!(caps, EtGoldCapabilities::NATIVE_PROTOCOL);

        let all = EtGoldCapabilities::ETGFX
            | EtGoldCapabilities::NATIVE_PROTOCOL
            | EtGoldCapabilities::ETGOLD_WORLD
            | EtGoldCapabilities::TERRITORY_HUD;
        assert_eq!(all, EtGoldCapabilities::KNOWN_MASK);
        assert_eq!(all.bits(), 0x0f);

        // Future capability bits survive `from_bits_retain` and are masked by `from_bits_truncate`.
        let future = EtGoldCapabilities::from_bits_retain(0x0080_0005);
        assert!(future.contains(EtGoldCapabilities::ETGFX | EtGoldCapabilities::ETGOLD_WORLD));
        assert_eq!(future.bits(), 0x0080_0005);
        assert_eq!(
            EtGoldCapabilities::from_bits_truncate(0x0080_0005),
            EtGoldCapabilities::ETGFX | EtGoldCapabilities::ETGOLD_WORLD
        );
    }

    #[test]
    fn etgold_userinfo_formatting_budget_and_parsing() {
        let value = client_etgold_userinfo();
        // Compact `<semver> <lowercase-hex>` leaves ample room inside 1024-byte MAX_INFO_STRING.
        let wire_pair_len = 1 + ETGOLD_USERINFO_KEY.len() + 1 + value.len();
        assert!(
            wire_pair_len <= 32,
            "etgold userinfo pair should stay compact, got {wire_pair_len} bytes: {value:?}"
        );
        assert!(!value.contains("0x"));

        let all = EtGoldCapabilities::KNOWN_MASK;
        let formatted = format_etgold_userinfo("1.2.3", all);
        assert_eq!(formatted, "1.2.3 f");
        let parsed = parse_etgold_userinfo(&formatted).unwrap();
        assert_eq!(parsed.version, SemVer::new(1, 2, 3));
        assert_eq!(parsed.capabilities, all);
        assert_eq!(parsed.to_userinfo_value(), "1.2.3 f");

        // Uppercase hex and unknown future bits parse cleanly without panicking.
        let future = parse_etgold_userinfo("2.10.4 1A0F").unwrap();
        assert_eq!(future.version, SemVer::new(2, 10, 4));
        assert_eq!(future.capabilities.bits(), 0x1a0f);

        // Untrusted / malformed payloads degrade to None.
        let overlong = format!("1.0.0 {}", "f".repeat(MAX_ETGOLD_USERINFO_LEN));
        for bad in [
            "",
            "0.1.5",
            "0.1.5 1 extra",
            "0.1.5 0x1",
            "0.1.5 -1",
            "0.1.5 +1",
            "0.1.5 123456789",
            "0.1.5 zzz",
            "0.1 1",
            "01.0.0 1",
            "0.1.5-rc1 1",
            overlong.as_str(),
        ] {
            assert_eq!(parse_etgold_userinfo(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn semver_parsing_and_compatibility_comparison() {
        assert_eq!(parse_semver("0.1.5"), Some(SemVer::new(0, 1, 5)));
        assert_eq!(parse_semver(" v1.20.300 "), Some(SemVer::new(1, 20, 300)));
        assert_eq!(SemVer::new(0, 1, 5).to_string(), "0.1.5");

        assert!(is_client_compatible("0.1.5", "0.1.5"));
        assert!(is_client_compatible("0.1.6", "0.1.5"));
        assert!(is_client_compatible("0.2.0", "0.1.9"));
        assert!(is_client_compatible("1.0.0", "0.99.99"));
        assert!(!is_client_compatible("0.1.5", "0.1.6"));
        assert!(!is_client_compatible("0.1.5", "0.2.0"));
        assert!(!is_client_compatible("0.1.5", "1.0.0"));
        assert!(!is_client_compatible("0.1.5", "garbage"));
        assert!(!is_client_compatible("garbage", "0.1.5"));

        let cur = SemVer::new(0, 1, 5);
        assert!(satisfies_etgold_min(cur, None));
        assert!(satisfies_etgold_min(cur, Some(SemVer::new(0, 1, 5))));
        assert!(satisfies_etgold_min(cur, Some(SemVer::new(0, 1, 0))));
        assert!(!satisfies_etgold_min(cur, Some(SemVer::new(0, 1, 6))));
        assert!(!satisfies_etgold_min(cur, Some(SemVer::new(0, 2, 0))));

        let huge = format!("{}.0.0", "9".repeat(MAX_SEMVER_LEN));
        for bad in [
            "",
            "0",
            "0.1",
            "0.1.2.3",
            "01.2.3",
            "0.01.3",
            "0.1.03",
            "0.1.5-rc1",
            "0.1.5+build",
            "-1.0.0",
            "+1.0.0",
            "a.b.c",
            huge.as_str(),
        ] {
            assert_eq!(parse_semver(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn systeminfo_profile_switch_parsing() {
        let native = InfoString::parse(r"\sv_serverid\7\etgold_profile\native");
        assert_eq!(
            parse_systeminfo_profile(&native),
            Some(ProtocolProfile::EtGoldNative)
        );

        let native_ci = InfoString::parse(r"\etgold_profile\ NATIVE ");
        assert_eq!(
            parse_systeminfo_profile(&native_ci),
            Some(ProtocolProfile::EtGoldNative)
        );

        let classic = InfoString::parse(r"\etgold_profile\classic");
        assert_eq!(
            parse_systeminfo_profile(&classic),
            Some(ProtocolProfile::EtLegacy)
        );

        let absent = InfoString::parse(r"\sv_serverid\7\sv_fps\20");
        assert_eq!(parse_systeminfo_profile(&absent), None);

        let unknown = InfoString::parse(r"\etgold_profile\experimental");
        assert_eq!(parse_systeminfo_profile(&unknown), None);
    }

    #[test]
    fn systeminfo_view_limits_parsing_bounds_and_sanitization() {
        let info = InfoString::parse(r"\sv_minViewDist\12000\sv_fogDist\18000");
        let limits = parse_systeminfo_view_limits(&info);
        assert!(!limits.is_empty());
        assert_eq!(limits.min_view_dist, Some(12_000.0));
        assert_eq!(limits.fog_dist, Some(18_000.0));

        // Positive values outside safe range clamp into [MIN, MAX].
        let clamped = parse_systeminfo_view_limits(&InfoString::parse(
            r"\sv_minViewDist\12\sv_fogDist\9999999",
        ));
        assert_eq!(clamped.min_view_dist, Some(MIN_SERVER_VIEW_DIST));
        assert_eq!(clamped.fog_dist, Some(MAX_SERVER_FOG_DIST));

        // Untrusted, zero, negative, non-finite, or overlong values degrade safely to None.
        let overlong = format!(r"\sv_minViewDist\{}", "9".repeat(32));
        for bad in [
            r"\sv_serverid\1",
            r"\sv_minViewDist\0\sv_fogDist\0",
            r"\sv_minViewDist\-500\sv_fogDist\-1",
            r"\sv_minViewDist\NaN\sv_fogDist\inf",
            r"\sv_minViewDist\garbage\sv_fogDist\",
            overlong.as_str(),
        ] {
            let parsed = parse_systeminfo_view_limits(&InfoString::parse(bad));
            assert!(parsed.is_empty(), "{bad:?} -> {parsed:?}");
        }

        // `apply_system_info` populates `view_limits` and registers server-controlled ROM cvars.
        let mut cvars = client_cvars();
        let change = apply_system_info(&mut cvars, r"\sv_minViewDist\14000\sv_fogDist\16000");
        assert_eq!(change.view_limits.min_view_dist, Some(14_000.0));
        assert_eq!(change.view_limits.fog_dist, Some(16_000.0));
        assert_eq!(cvars.get_str(SV_MIN_VIEW_DIST_KEY), Some("14000"));
        assert_eq!(cvars.get_str(SV_FOG_DIST_KEY), Some("16000"));
    }

    #[test]
    fn systeminfo_maps_format_and_parse_prioritize_egw_and_sanitize() {
        let formatted = format_systeminfo_maps(
            &["Iron_Valley", "tank_arena", "../evil"],
            &["oasis", "goldrush", "iron_valley"],
        );
        assert_eq!(formatted, "goldrush iron_valley oasis tank_arena");

        let info = InfoString::parse(&format!(r"\{SV_ETGOLD_MAPS_KEY}\{formatted} ../bad;cmd"));
        assert_eq!(
            parse_systeminfo_maps(&info),
            vec!["goldrush", "iron_valley", "oasis", "tank_arena"]
        );

        let many_bsp: Vec<String> = (0..160).map(|i| format!("custom_bsp_{i:03}")).collect();
        let bounded = format_systeminfo_maps(&["iron_valley".to_owned()], &many_bsp);
        assert!(bounded.len() <= MAX_SV_ETGOLD_MAPS_LEN);
        assert!(bounded.split_whitespace().any(|m| m == "iron_valley"));
    }
}
