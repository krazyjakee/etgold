//! Out-of-band (OOB) connectionless UDP packets (`0xFFFFFFFF` header) for Protocol 84 / ET:Legacy.
//!
//! Covers:
//! - Master server queries (`getservers 84 full empty`, `getserversExt`, `getBlockedServers`) &
//!   binary response parser
//! - Server browser queries (`getstatus`, `getinfo`) & response parsers
//! - Client connection handshake (`getchallenge`, `challengeResponse`, Huffman-compressed
//!   `connect`, `connectResponse`, `disconnect`, `print`)

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use etgold_cvar::{CvarError, InfoString};
use serde::{Deserialize, Serialize};

use crate::error::NetError;
use crate::huffman;
use crate::protocol::PROTOCOL_VERSION;
use crate::systeminfo::{SemVer, parse_semver};

/// Connectionless OOB packet 4-byte prefix (`-1i32` / `0xFFFFFFFF`).
pub const OOB_HEADER: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];
/// Byte offset where Huffman compression begins in a `connect` packet (`"\xff\xff\xff\xffconnect "`).
pub const CONNECT_HUFFMAN_OFFSET: usize = 12;
/// `infoResponse` / `statusResponse` key advertising an ETGold server mode (`classic` | `native`).
pub const ETGOLD_MODE_KEY: &str = "etgold_mode";
/// `infoResponse` / `statusResponse` key advertising the minimum ETGold client semver.
pub const ETGOLD_MIN_KEY: &str = "etgold_min";
/// Connectionless PunkBuster OOB packet prefix immediately following `0xFFFFFFFF` (`"PB_"`).
pub const PB_OOB_PREFIX: &[u8] = b"PB_";
/// Maximum accepted payload length (excluding the 8-byte `0xFFFFFFFF PB_<tag>` header) for a
/// PunkBuster OOB packet (anti-OOM bound for untrusted UDP input).
pub const MAX_PB_PAYLOAD_LEN: usize = 2048;

/// Decoded PunkBuster OOB packet (`0xFFFFFFFF PB_<tag><payload>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PunkBusterPacket {
    /// Single ASCII routing tag byte following `"PB_"` (e.g. `b'C'`, `b'S'`, `b'I'`, `b'O'`,
    /// `b'P'`, `b'U'`, `b'Y'`).
    pub tag: u8,
    /// Raw binary payload bytes following `PB_<tag>` (bounded by [`MAX_PB_PAYLOAD_LEN`]).
    pub payload: Vec<u8>,
}

impl PunkBusterPacket {
    /// Returns the ASCII routing tag character if printable ASCII.
    #[must_use]
    pub const fn tag_char(&self) -> Option<char> {
        if self.tag.is_ascii_graphic() {
            Some(self.tag as char)
        } else {
            None
        }
    }

    /// Returns `true` for client-destined PunkBuster tags (`'C'`, `'I'`, `'O'`, `'U'`, `'Y'`).
    #[must_use]
    pub const fn is_client_bound(&self) -> bool {
        matches!(self.tag, b'C' | b'I' | b'O' | b'U' | b'Y')
    }

    /// Returns `true` for server-destined PunkBuster tags (`'S'`, `'P'`, `'I'`, `'O'`, `'U'`).
    #[must_use]
    pub const fn is_server_bound(&self) -> bool {
        matches!(self.tag, b'S' | b'P' | b'I' | b'O' | b'U')
    }
}

/// Returns `true` when `info` advertises PunkBuster enabled (`punkbuster` or `sv_punkbuster`
/// is non-zero).
#[must_use]
pub fn parse_punkbuster_flag(info: &InfoString) -> bool {
    let check = |key: &str| {
        info.get(key)
            .is_some_and(|v| v.trim().parse::<i32>().unwrap_or(0) != 0)
    };
    check("punkbuster") || check("sv_punkbuster")
}

/// Operating mode advertised by an ETGold server in `infoResponse` / `statusResponse`
/// (`etgold_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EtGoldServerMode {
    /// Protocol 84 (`EtLegacy` profile), stock 64-client / 1024-entity limits.
    Classic,
    /// Extended ETGold Native mode (128 clients, 8192 entities, ETGold World).
    /// Still advertises `protocol 84` so legacy server browsers and masters list it.
    Native,
}

impl EtGoldServerMode {
    /// Case-insensitive parser for the `etgold_mode` info value (`"classic"` | `"native"`).
    ///
    /// Untrusted or malformed values degrade gracefully to `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if trimmed.len() > 16 {
            return None;
        }
        if trimmed.eq_ignore_ascii_case("classic") {
            Some(Self::Classic)
        } else if trimmed.eq_ignore_ascii_case("native") {
            Some(Self::Native)
        } else {
            None
        }
    }

    /// Canonical lowercase wire representation (`"classic"` or `"native"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Native => "native",
        }
    }
}

impl fmt::Display for EtGoldServerMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Extracts and validates (`etgold_mode`, `etgold_min`) from a server `infoResponse` or
/// `statusResponse` [`InfoString`]. Absent or malformed values return `None`.
#[must_use]
pub fn parse_etgold_server_info(info: &InfoString) -> (Option<EtGoldServerMode>, Option<SemVer>) {
    let mode = info.get(ETGOLD_MODE_KEY).and_then(EtGoldServerMode::parse);
    let min_version = info.get(ETGOLD_MIN_KEY).and_then(parse_semver);
    (mode, min_version)
}

/// Annotates a server `infoResponse` / `statusResponse` [`InfoString`] with ETGold metadata
/// (`etgold_mode` and optional `etgold_min`) while keeping `protocol` set to `84`
/// ([`PROTOCOL_VERSION`]) so ET:Legacy browsers and master servers keep listing the server.
pub fn set_etgold_server_info(
    info: &mut InfoString,
    mode: EtGoldServerMode,
    min_version: Option<SemVer>,
) -> Result<(), CvarError> {
    info.set("protocol", &PROTOCOL_VERSION.to_string())?;
    info.set(ETGOLD_MODE_KEY, mode.as_str())?;
    if let Some(min) = min_version {
        info.set(ETGOLD_MIN_KEY, &min.to_string())?;
    }
    Ok(())
}

/// A single player entry parsed from a server `statusResponse` OOB packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusPlayer {
    /// Player score / XP.
    pub score: i32,
    /// Player ping in milliseconds (`0` for bots).
    pub ping: i32,
    /// Player name (may include W:ET color codes such as `^1`).
    pub name: String,
}

/// Parsed server `statusResponse` OOB packet (`getstatus` reply).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStatus {
    /// Server socket address that sent the reply.
    pub address: SocketAddr,
    /// Server cvar key-value info (`sv_hostname`, `mapname`, `g_gametype`, etc.).
    pub info: InfoString,
    /// Connected player entries.
    pub players: Vec<StatusPlayer>,
    /// Measured round-trip ping in milliseconds.
    pub ping_ms: u32,
    /// Parsed ETGold server mode (`etgold_mode`), if advertised and valid.
    #[serde(default)]
    pub etgold_mode: Option<EtGoldServerMode>,
    /// Parsed minimum ETGold client version (`etgold_min`), if advertised and valid.
    #[serde(default)]
    pub etgold_min: Option<SemVer>,
    /// Whether the server advertises PunkBuster enabled (`sv_punkbuster` / `punkbuster`).
    #[serde(default)]
    pub punkbuster: bool,
}

/// Parsed server `infoResponse` OOB packet (`getinfo` reply).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Server socket address that sent the reply.
    pub address: SocketAddr,
    /// Server info key-value pairs (`hostname`, `mapname`, `clients`, `sv_maxclients`, etc.).
    pub info: InfoString,
    /// Measured round-trip ping in milliseconds.
    pub ping_ms: u32,
    /// Parsed ETGold server mode (`etgold_mode`), if advertised and valid.
    #[serde(default)]
    pub etgold_mode: Option<EtGoldServerMode>,
    /// Parsed minimum ETGold client version (`etgold_min`), if advertised and valid.
    #[serde(default)]
    pub etgold_min: Option<SemVer>,
    /// Whether the server advertises PunkBuster enabled (`punkbuster` / `sv_punkbuster`).
    #[serde(default)]
    pub punkbuster: bool,
}

/// Parsed `challengeResponse` OOB packet from a game server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeResponse {
    /// Server-issued challenge integer to echo in the `connect` packet and XOR keys.
    pub challenge: i32,
    /// Optional ET:Legacy `onlyVisibleClients` flag (`Cmd_Argv(2)`).
    pub only_visible_clients: bool,
}

/// Decoded connectionless OOB packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OobPacket {
    /// `challengeResponse <challenge> [onlyVisibleClients]`
    ChallengeResponse(ChallengeResponse),
    /// `connectResponse`
    ConnectResponse,
    /// `infoResponse\n\key\val...`
    InfoResponse(ServerInfo),
    /// `statusResponse\n\key\val...\n<players...>`
    StatusResponse(ServerStatus),
    /// `getserversResponse` or `getserversExtResponse` server address list.
    GetServersResponse(Vec<SocketAddr>),
    /// `getBlockedServersResponse` address list (ET:Legacy master block list).
    BlockedServersResponse(Vec<SocketAddr>),
    /// `disconnect [reason]`
    Disconnect(Option<String>),
    /// `print\n<message>`
    Print(String),
    /// `echo <payload>`
    Echo(String),
    /// PunkBuster OOB packet (`0xFFFFFFFF PB_<tag><payload>`).
    PunkBuster(PunkBusterPacket),
    /// Unrecognized OOB command and raw payload after `0xFFFFFFFF`.
    Unknown {
        /// First command token.
        command: String,
        /// Raw body text after `0xFFFFFFFF`.
        body: String,
    },
}

/// Returns `true` if `packet` starts with the 4-byte `0xFFFFFFFF` OOB header.
#[must_use]
#[inline]
pub fn is_oob_packet(packet: &[u8]) -> bool {
    packet.len() >= 4 && packet[..4] == OOB_HEADER
}

/// Build a generic ASCII OOB packet (`0xFFFFFFFF` + `text`).
#[must_use]
pub fn build_oob_print(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + text.len());
    out.extend_from_slice(&OOB_HEADER);
    out.extend_from_slice(text.as_bytes());
    out
}

/// Build a master server `getservers <protocol> [flags]` OOB query.
#[must_use]
pub fn build_getservers_query(protocol: u32, extra_flags: &str) -> Vec<u8> {
    let flags = extra_flags.trim();
    if flags.is_empty() {
        build_oob_print(&format!("getservers {protocol}"))
    } else {
        build_oob_print(&format!("getservers {protocol} {flags}"))
    }
}

/// Build the canonical Protocol 84 master server query (`getservers 84 full empty`).
#[must_use]
pub fn build_getservers_84() -> Vec<u8> {
    build_getservers_query(84, "full empty")
}

/// Build an extended ET:Legacy / dpmaster `getserversExt` OOB query.
#[must_use]
pub fn build_getservers_ext_query(
    game_name: &str,
    protocol: u32,
    ipv6: bool,
    extra_flags: &str,
) -> Vec<u8> {
    let mut cmd = format!("getserversExt {game_name} {protocol}");
    if ipv6 {
        cmd.push_str(" ipv6");
    }
    let flags = extra_flags.trim();
    if !flags.is_empty() {
        cmd.push(' ');
        cmd.push_str(flags);
    }
    build_oob_print(&cmd)
}

/// Which master response a [`ServerListResponse`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServerListKind {
    /// `getserversResponse` (IPv4 `\` entries only).
    Standard,
    /// `getserversExtResponse` (IPv4 `\` and IPv6 `/` entries).
    Extended,
    /// `getBlockedServersResponse` (ET:Legacy master block list, extended format).
    Blocked,
}

/// Parsed master server list datagram (`CL_ParseResponseServers`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerListResponse {
    /// Response header kind.
    pub kind: ServerListKind,
    /// Server addresses in datagram order (may contain duplicates across datagrams).
    pub servers: Vec<SocketAddr>,
    /// `true` when the `EOT` (or `EOF`) terminator was seen, i.e. this is the master's last
    /// datagram for the query.
    pub complete: bool,
}

/// Parse a master server `getserversResponse` or `getserversExtResponse` OOB packet.
///
/// Extracts 6-byte IPv4 (`\xxxxpp`) entries and, for extended responses, 18-byte IPv6 (`/x*16pp`)
/// entries until `EOT`/`EOF` or the end of the datagram.
pub fn parse_getservers_response(packet: &[u8]) -> Result<Vec<SocketAddr>, NetError> {
    let list = parse_server_list(packet)?;
    if list.kind == ServerListKind::Blocked {
        return Err(NetError::InvalidOob(
            "expected getserversResponse or getserversExtResponse".to_owned(),
        ));
    }
    Ok(list.servers)
}

/// Parse any master list datagram (`getserversResponse`, `getserversExtResponse` or
/// `getBlockedServersResponse`), reporting whether the `EOT` terminator was reached.
pub fn parse_server_list(packet: &[u8]) -> Result<ServerListResponse, NetError> {
    if !is_oob_packet(packet) {
        return Err(NetError::InvalidOob(
            "missing 0xFFFFFFFF OOB header".to_owned(),
        ));
    }

    let body = &packet[4..];
    let (kind, header_len) = if body.starts_with(b"getserversExtResponse") {
        (ServerListKind::Extended, b"getserversExtResponse".len())
    } else if body.starts_with(b"getserversResponse") {
        (ServerListKind::Standard, b"getserversResponse".len())
    } else if body.starts_with(b"getBlockedServersResponse") {
        (ServerListKind::Blocked, b"getBlockedServersResponse".len())
    } else {
        return Err(NetError::InvalidOob(
            "expected getserversResponse, getserversExtResponse or getBlockedServersResponse"
                .to_owned(),
        ));
    };
    let extended = kind != ServerListKind::Standard;

    let mut pos = header_len;
    while pos < body.len() && body[pos] != b'\\' && (!extended || body[pos] != b'/') {
        pos += 1;
    }

    let mut servers = Vec::new();
    let mut complete = false;
    while pos < body.len() {
        let delim = body[pos];
        if delim == b'\\' {
            pos += 1;
            if is_eot_marker(&body[pos..]) {
                complete = true;
                break;
            }
            if pos + 6 > body.len() {
                break;
            }
            let ip = Ipv4Addr::new(body[pos], body[pos + 1], body[pos + 2], body[pos + 3]);
            let port = u16::from_be_bytes([body[pos + 4], body[pos + 5]]);
            pos += 6;
            servers.push(SocketAddr::V4(SocketAddrV4::new(ip, port)));
        } else if extended && delim == b'/' {
            pos += 1;
            if is_eot_marker(&body[pos..]) {
                complete = true;
                break;
            }
            if pos + 18 > body.len() {
                break;
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&body[pos..pos + 16]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([body[pos + 16], body[pos + 17]]);
            pos += 18;
            servers.push(SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0)));
        } else {
            break;
        }
    }

    Ok(ServerListResponse {
        kind,
        servers,
        complete,
    })
}

/// Build the ET:Legacy `getBlockedServers <protocol>` master query (`CL_GlobalBlockedServers_f`).
#[must_use]
pub fn build_get_blocked_servers(protocol: u32) -> Vec<u8> {
    build_oob_print(&format!("getBlockedServers {protocol}"))
}

fn is_eot_marker(slice: &[u8]) -> bool {
    if !(slice.starts_with(b"EOT") || slice.starts_with(b"EOF")) {
        return false;
    }
    // `EOT` is either followed by NUL padding (`EOT\0\0\0`) or ends the packet; guard against a
    // literal IPv4 address whose first three octets happen to be `69.79.84.x` (`"EOT"`).
    slice.len() < 6 || (slice[3] == 0 && slice[4] == 0 && slice[5] == 0)
}

/// Build a `getstatus` OOB server query.
#[must_use]
pub fn build_getstatus(challenge: Option<&str>) -> Vec<u8> {
    match challenge {
        Some(ch) if !ch.is_empty() => build_oob_print(&format!("getstatus {ch}")),
        _ => build_oob_print("getstatus"),
    }
}

/// Build a `getinfo` OOB server query.
#[must_use]
pub fn build_getinfo(challenge: Option<&str>) -> Vec<u8> {
    match challenge {
        Some(ch) if !ch.is_empty() => build_oob_print(&format!("getinfo {ch}")),
        _ => build_oob_print("getinfo"),
    }
}

/// Build an `infoResponse\n<infostring>` OOB packet for server replies.
#[must_use]
pub fn build_info_response(info: &InfoString) -> Vec<u8> {
    build_oob_print(&format!("infoResponse\n{}", info.to_wire_string()))
}

/// Build a `statusResponse\n<infostring>\n<players...>` OOB packet for server replies.
#[must_use]
pub fn build_status_response(info: &InfoString, players: &[StatusPlayer]) -> Vec<u8> {
    use std::fmt::Write as _;

    let mut body = format!("statusResponse\n{}\n", info.to_wire_string());
    for player in players {
        let clean_name: String = player
            .name
            .chars()
            .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
            .collect();
        let _ = writeln!(body, "{} {} \"{clean_name}\"", player.score, player.ping);
    }
    build_oob_print(&body)
}

/// Parse a `statusResponse` OOB packet into [`ServerStatus`].
pub fn parse_status_response(
    packet: &[u8],
    address: SocketAddr,
    ping_ms: u32,
) -> Result<ServerStatus, NetError> {
    let text = strip_oob_text(packet)?;
    let mut lines = text.split('\n');
    let first = lines
        .next()
        .unwrap_or_default()
        .trim_end_matches(['\r', '\0']);
    if !first.eq_ignore_ascii_case("statusResponse") {
        return Err(NetError::InvalidOob(format!(
            "expected statusResponse, got '{first}'"
        )));
    }

    let info_line = lines
        .next()
        .unwrap_or_default()
        .trim_end_matches(['\r', '\0']);
    let info = InfoString::parse(info_line);
    let (etgold_mode, etgold_min) = parse_etgold_server_info(&info);
    let punkbuster = parse_punkbuster_flag(&info);

    let mut players = Vec::new();
    for raw_line in lines {
        let line = raw_line.trim_matches(['\r', '\0', ' ', '\t']);
        if line.is_empty() {
            continue;
        }
        if let Some(player) = parse_status_player_line(line) {
            players.push(player);
        }
    }

    Ok(ServerStatus {
        address,
        info,
        players,
        ping_ms,
        etgold_mode,
        etgold_min,
        punkbuster,
    })
}

fn parse_status_player_line(line: &str) -> Option<StatusPlayer> {
    let mut parts = line.splitn(3, ' ');
    let score: i32 = parts.next()?.parse().ok()?;
    let ping: i32 = parts.next()?.parse().ok()?;
    let rest = parts.next().unwrap_or_default().trim();
    let name = if let Some(after_open) = rest.strip_prefix('"') {
        after_open.split('"').next().unwrap_or_default().to_owned()
    } else {
        rest.to_owned()
    };
    Some(StatusPlayer { score, ping, name })
}

/// Parse an `infoResponse` OOB packet into [`ServerInfo`].
pub fn parse_info_response(
    packet: &[u8],
    address: SocketAddr,
    ping_ms: u32,
) -> Result<ServerInfo, NetError> {
    let text = strip_oob_text(packet)?;
    let mut lines = text.split('\n');
    let first = lines
        .next()
        .unwrap_or_default()
        .trim_end_matches(['\r', '\0']);
    if !first.eq_ignore_ascii_case("infoResponse") {
        return Err(NetError::InvalidOob(format!(
            "expected infoResponse, got '{first}'"
        )));
    }

    let info_line = lines
        .next()
        .unwrap_or_default()
        .trim_end_matches(['\r', '\0']);
    let info = InfoString::parse(info_line);
    let (etgold_mode, etgold_min) = parse_etgold_server_info(&info);
    let punkbuster = parse_punkbuster_flag(&info);

    Ok(ServerInfo {
        address,
        info,
        ping_ms,
        etgold_mode,
        etgold_min,
        punkbuster,
    })
}

/// Build a `getchallenge` OOB handshake initiation packet.
#[must_use]
pub fn build_getchallenge() -> Vec<u8> {
    build_oob_print("getchallenge")
}

/// Parse a server `challengeResponse <challenge> [onlyVisibleClients]` OOB packet.
pub fn parse_challenge_response(packet: &[u8]) -> Result<ChallengeResponse, NetError> {
    let text = strip_oob_text(packet)?;
    let first_line = text
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_matches(['\r', '\0', ' ', '\t']);
    let mut tokens = first_line.split_whitespace();
    let cmd = tokens.next().unwrap_or_default();
    if !cmd.eq_ignore_ascii_case("challengeResponse") {
        return Err(NetError::InvalidOob(format!(
            "expected challengeResponse, got '{cmd}'"
        )));
    }
    let challenge_str = tokens
        .next()
        .ok_or_else(|| NetError::InvalidOob("challengeResponse missing challenge number".into()))?;
    let challenge = challenge_str
        .parse::<i32>()
        .map_err(|_| NetError::InvalidOob(format!("invalid challenge number '{challenge_str}'")))?;
    let only_visible_clients = tokens
        .next()
        .and_then(|s| s.parse::<i32>().ok())
        .is_some_and(|v| v != 0);

    Ok(ChallengeResponse {
        challenge,
        only_visible_clients,
    })
}

/// Build a Protocol 84 `connect` OOB packet with adaptive Huffman compression starting at byte 12
/// (immediately after `"\xff\xff\xff\xffconnect "`), matching `CL_CheckForResend` ->
/// `NET_OutOfBandData` -> `Huff_Compress(&mbuf, 12)`.
///
/// Fails (instead of panicking) if the payload exceeds the 16-bit `Huff_Compress` length.
pub fn build_connect_packet(userinfo: &InfoString) -> Result<Vec<u8>, NetError> {
    let wire = userinfo.to_wire_string();
    let mut plain = Vec::with_capacity(CONNECT_HUFFMAN_OFFSET + wire.len() + 2);
    plain.extend_from_slice(&OOB_HEADER);
    plain.extend_from_slice(b"connect ");
    plain.push(b'"');
    plain.extend_from_slice(wire.as_bytes());
    plain.push(b'"');

    huffman::compress_at_offset(&plain, CONNECT_HUFFMAN_OFFSET)
}

/// Decompress and parse a Protocol 84 `connect` OOB packet back into its [`InfoString`]
/// (matching `SV_ConnectionlessPacket` -> `Huff_Decompress(msg, 12)`).
pub fn parse_connect_packet(packet: &[u8]) -> Result<InfoString, NetError> {
    if !is_oob_packet(packet) {
        return Err(NetError::InvalidOob(
            "missing 0xFFFFFFFF OOB header".to_owned(),
        ));
    }
    if packet.len() < CONNECT_HUFFMAN_OFFSET || &packet[4..CONNECT_HUFFMAN_OFFSET] != b"connect " {
        return Err(NetError::InvalidOob(
            "expected '\\xff\\xff\\xff\\xffconnect ' prefix".to_owned(),
        ));
    }
    let decompressed = huffman::decompress_at_offset(packet, CONNECT_HUFFMAN_OFFSET, 4096)?;
    let body = etgold_vfs::decode_et_wire_text(&decompressed[CONNECT_HUFFMAN_OFFSET..]);
    let trimmed = body
        .trim_matches(['\0', '\r', '\n', ' ', '\t'])
        .trim_matches('"');
    Ok(InfoString::parse(trimmed))
}

/// Validate a `connectResponse` OOB packet from the server.
pub fn parse_connect_response(packet: &[u8]) -> Result<(), NetError> {
    let text = strip_oob_text(packet)?;
    let cmd = text
        .split(['\n', '\r', '\0', ' ', '\t'])
        .next()
        .unwrap_or_default();
    if cmd.eq_ignore_ascii_case("connectResponse") {
        Ok(())
    } else {
        Err(NetError::InvalidOob(format!(
            "expected connectResponse, got '{cmd}'"
        )))
    }
}

/// Parse an OOB `disconnect` packet, returning `Ok(Some(reason))` if a reason is included, or
/// `Ok(None)` if it is a bare `disconnect` packet.
pub fn parse_disconnect(packet: &[u8]) -> Result<Option<String>, NetError> {
    let text = strip_oob_text(packet)?;
    let first_line = text
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_matches(['\r', '\0']);
    let mut parts = first_line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or_default();
    if !cmd.eq_ignore_ascii_case("disconnect") {
        return Err(NetError::InvalidOob(format!(
            "expected disconnect, got '{cmd}'"
        )));
    }
    let reason = parts
        .next()
        .map(|s| s.trim().trim_matches('"').to_owned())
        .filter(|s| !s.is_empty());
    Ok(reason)
}

/// Default message-of-the-day server (`com_motdServer`). Empty by default so ETGold never
/// queries ET:Legacy's `motd.etlegacy.com`.
pub const MOTD_SERVER_NAME: &str = "";
/// Default MOTD server port (`PORT_MOTD`).
pub const PORT_MOTD: u16 = 27951;

/// Build a `getmotd "\challenge\<c>\version\<v>\platform\<p>"` query (`CL_RequestMotd`).
#[must_use]
pub fn build_getmotd(challenge: &str, version: &str, platform: &str) -> Vec<u8> {
    let mut info = InfoString::new();
    for (key, value) in [
        ("challenge", challenge),
        ("version", version),
        ("platform", platform),
    ] {
        let value: String = value
            .chars()
            .filter(|c| !matches!(c, '\\' | '"' | ';'))
            .collect();
        let _ = info.set(key, &value);
    }
    build_oob_print(&format!("getmotd \"{}\"", info.to_wire_string()))
}

/// Parse a `motd "\challenge\<c>\motd\<text>"` reply (`CL_MotdPacket`). Returns the MOTD text
/// when the packet is a `motd` reply carrying `challenge`, `None` otherwise.
#[must_use]
pub fn parse_motd_response(packet: &[u8], challenge: &str) -> Option<String> {
    let text = strip_oob_text(packet).ok()?;
    let line = text.split('\n').next()?.trim_matches(['\r', '\0', ' ']);
    let (cmd, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    if !cmd.eq_ignore_ascii_case("motd") {
        return None;
    }
    let rest = rest.trim();
    let rest = rest.strip_prefix('"').unwrap_or(rest);
    let rest = rest.strip_suffix('"').unwrap_or(rest);
    let info = InfoString::parse(rest);
    (info.get("challenge") == Some(challenge)).then(|| info.get("motd").unwrap_or("").to_owned())
}

/// Build a PunkBuster OOB packet (`0xFFFFFFFF` + `"PB_"` + `tag` + `payload`).
///
/// Rejects non-ASCII-graphic routing tags and payloads exceeding [`MAX_PB_PAYLOAD_LEN`].
pub fn build_pb_oob_packet(tag: u8, payload: &[u8]) -> Result<Vec<u8>, NetError> {
    if !tag.is_ascii_graphic() {
        return Err(NetError::InvalidOob(format!(
            "invalid PunkBuster tag byte 0x{tag:02x}"
        )));
    }
    if payload.len() > MAX_PB_PAYLOAD_LEN {
        return Err(NetError::InvalidOob(format!(
            "PunkBuster payload length {} exceeds max {MAX_PB_PAYLOAD_LEN}",
            payload.len()
        )));
    }
    let mut out = Vec::with_capacity(OOB_HEADER.len() + PB_OOB_PREFIX.len() + 1 + payload.len());
    out.extend_from_slice(&OOB_HEADER);
    out.extend_from_slice(PB_OOB_PREFIX);
    out.push(tag);
    out.extend_from_slice(payload);
    Ok(out)
}

/// Parse a PunkBuster OOB packet (`0xFFFFFFFF PB_<tag><payload>`).
pub fn parse_pb_oob_packet(packet: &[u8]) -> Result<PunkBusterPacket, NetError> {
    if !is_oob_packet(packet) {
        return Err(NetError::InvalidOob(
            "missing 0xFFFFFFFF OOB header".to_owned(),
        ));
    }
    let body = &packet[4..];
    if body.len() < PB_OOB_PREFIX.len() + 1 || !body.starts_with(PB_OOB_PREFIX) {
        return Err(NetError::InvalidOob(
            "expected 'PB_<tag>' PunkBuster OOB prefix".to_owned(),
        ));
    }
    let tag = body[PB_OOB_PREFIX.len()];
    if !tag.is_ascii_graphic() {
        return Err(NetError::InvalidOob(format!(
            "invalid PunkBuster tag byte 0x{tag:02x}"
        )));
    }
    let payload = &body[PB_OOB_PREFIX.len() + 1..];
    if payload.len() > MAX_PB_PAYLOAD_LEN {
        return Err(NetError::InvalidOob(format!(
            "PunkBuster payload length {} exceeds max {MAX_PB_PAYLOAD_LEN}",
            payload.len()
        )));
    }
    Ok(PunkBusterPacket {
        tag,
        payload: payload.to_vec(),
    })
}

/// Parse any connectionless OOB packet (`0xFFFFFFFF` prefix) into [`OobPacket`].
pub fn parse_oob_packet(
    packet: &[u8],
    from: SocketAddr,
    ping_ms: u32,
) -> Result<OobPacket, NetError> {
    if !is_oob_packet(packet) {
        return Err(NetError::InvalidOob(
            "packet does not start with 0xFFFFFFFF".to_owned(),
        ));
    }

    let body = &packet[4..];
    if body.starts_with(PB_OOB_PREFIX) {
        return Ok(OobPacket::PunkBuster(parse_pb_oob_packet(packet)?));
    }
    if body.starts_with(b"getserversResponse")
        || body.starts_with(b"getserversExtResponse")
        || body.starts_with(b"getBlockedServersResponse")
    {
        let list = parse_server_list(packet)?;
        return Ok(match list.kind {
            ServerListKind::Blocked => OobPacket::BlockedServersResponse(list.servers),
            _ => OobPacket::GetServersResponse(list.servers),
        });
    }

    let text = strip_oob_text(packet)?;
    let first_line = text
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_matches(['\r', '\0']);
    let cmd = first_line.split_whitespace().next().unwrap_or_default();

    if cmd.eq_ignore_ascii_case("challengeResponse") {
        Ok(OobPacket::ChallengeResponse(parse_challenge_response(
            packet,
        )?))
    } else if cmd.eq_ignore_ascii_case("connectResponse") {
        Ok(OobPacket::ConnectResponse)
    } else if cmd.eq_ignore_ascii_case("infoResponse") {
        Ok(OobPacket::InfoResponse(parse_info_response(
            packet, from, ping_ms,
        )?))
    } else if cmd.eq_ignore_ascii_case("statusResponse") {
        Ok(OobPacket::StatusResponse(parse_status_response(
            packet, from, ping_ms,
        )?))
    } else if cmd.eq_ignore_ascii_case("disconnect") {
        Ok(OobPacket::Disconnect(parse_disconnect(packet)?))
    } else if cmd.eq_ignore_ascii_case("print") {
        let msg = text
            .split_once('\n')
            .map(|(_, rest)| rest.trim_end_matches('\0').to_owned())
            .unwrap_or_default();
        Ok(OobPacket::Print(msg))
    } else if cmd.eq_ignore_ascii_case("echo") {
        let payload = first_line
            .split_once(char::is_whitespace)
            .map(|(_, rest)| rest.trim().to_owned())
            .unwrap_or_default();
        Ok(OobPacket::Echo(payload))
    } else {
        Ok(OobPacket::Unknown {
            command: cmd.to_owned(),
            body: text.trim_end_matches('\0').to_owned(),
        })
    }
}

/// Client-side long protocol mismatch message shown for `[err_prot]` (`PROTOCOL_MISMATCH_ERROR_LONG`).
pub const PROTOCOL_MISMATCH_ERROR_LONG: &str = "ERROR: Protocol Mismatch Between Client and Server.\n\nThe server you attempted to join is running an incompatible version of the game.\nYou or the server may be running older versions of the game. Press the auto-update button if it appears on the Main Menu screen.";

/// Classified OOB `print` body (`CL_PrintPacket` markups).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerPrint {
    /// `[err_dialog]<msg>`: abort the connection and show `msg`.
    Dialog(String),
    /// `[err_prot]<msg>`: protocol error; the client shows its own mismatch text.
    ProtocolMismatch(String),
    /// `[err_update]<msg>`: abort and suggest an update.
    Update(String),
    /// `et://...`: redirect to another server.
    Redirect(String),
    /// Ordinary text (rcon replies, `Server is full.`, ban messages, ...).
    Plain(String),
}

impl ServerPrint {
    /// Classify a print body by its case-insensitive markup prefix.
    #[must_use]
    pub fn classify(text: &str) -> Self {
        fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
            s.get(..prefix.len())
                .filter(|p| p.eq_ignore_ascii_case(prefix))
                .map(|_| &s[prefix.len()..])
        }
        if let Some(rest) = strip_ci(text, "[err_dialog]") {
            Self::Dialog(rest.to_owned())
        } else if let Some(rest) = strip_ci(text, "[err_prot]") {
            Self::ProtocolMismatch(rest.to_owned())
        } else if let Some(rest) = strip_ci(text, "[err_update]") {
            Self::Update(rest.to_owned())
        } else if strip_ci(text, "et://").is_some() {
            Self::Redirect(text.trim_end().to_owned())
        } else {
            Self::Plain(text.to_owned())
        }
    }

    /// Whether this print terminates a connection attempt regardless of state.
    #[must_use]
    pub fn is_error(&self) -> bool {
        !matches!(self, Self::Plain(_))
    }

    /// User-facing message (`clc.serverMessage` / `com_errorMessage`), trimmed.
    #[must_use]
    pub fn user_message(&self) -> String {
        match self {
            Self::ProtocolMismatch(_) => PROTOCOL_MISMATCH_ERROR_LONG.to_owned(),
            Self::Dialog(m) | Self::Update(m) | Self::Redirect(m) | Self::Plain(m) => {
                m.trim().to_owned()
            }
        }
    }
}

/// Build an OOB `rcon <password> <command>` packet, NUL-terminated as sent by `CL_Rcon_f`.
#[must_use]
pub fn build_rcon(password: &str, command: &str) -> Vec<u8> {
    let mut pkt = build_oob_print(&format!("rcon {password} {command}"));
    pkt.push(0);
    pkt
}

impl ServerStatus {
    /// Console rendering used by `serverstatus` (`CL_ServerStatusResponse`).
    #[must_use]
    pub fn to_console_text(&self) -> String {
        let mut out = format!("Server ({}):\n", self.address);
        for (key, value) in self.info.iter() {
            out.push_str(&format!("{key:<23} {value}\n"));
        }
        out.push_str("\nPlayers:\nnum: score: ping: name:\n");
        for (i, p) in self.players.iter().enumerate() {
            out.push_str(&format!(
                "{i:<3}  {:<5}  {:<4}  {}\n",
                p.score, p.ping, p.name
            ));
        }
        out
    }
}

fn strip_oob_text(packet: &[u8]) -> Result<String, NetError> {
    if !is_oob_packet(packet) {
        return Err(NetError::InvalidOob(
            "missing 0xFFFFFFFF OOB header".to_owned(),
        ));
    }
    Ok(etgold_vfs::decode_et_wire_text(&packet[4..]).into_owned())
}

#[cfg(test)]
mod tests;
