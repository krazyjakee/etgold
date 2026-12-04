use std::collections::BTreeMap;
use std::sync::Arc;

use etgold_cvar::InfoString;
use etgold_vfs::{UdpBlockStatus, UdpDownloadSession, Vfs};
use serde::{Deserialize, Serialize};

use super::history::Snapshot;
use crate::error::NetError;
use crate::protocol::{EntityState, ProtocolProfile};
use crate::systeminfo::parse_systeminfo_profile;

/// Sentinel block index indicating a WWW HTTP download redirect (`DLTYPE_WWW = -1`).
pub const DLTYPE_WWW: i16 = -1;
/// Download flag: server disconnects client while downloading (`DL_FLAG_DISCON`).
pub const DL_FLAG_DISCON: i32 = 1 << 0;
/// Download flag: fallback web page URL (`DL_FLAG_URL`).
pub const DL_FLAG_URL: i32 = 1 << 1;

/// Parsed `svc_gamestate` payload sent by the server on map load / connect.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Gamestate {
    /// Initial reliable server command sequence number.
    pub server_command_sequence: i32,
    /// Configstring table (`0..1024`), where `0 = CS_SERVERINFO` and `1 = CS_SYSTEMINFO`.
    pub configstrings: BTreeMap<u16, String>,
    /// Entity baselines keyed by entity index (`0..1024` Classic, `0..8192` Native).
    pub baselines: BTreeMap<u16, EntityState>,
    /// Local client slot number (`0..63` Classic, `0..127` Native).
    pub client_num: i32,
    /// Checksum feed used for `sv_pure 1` pak checksums and `clc_move` delta keys.
    pub checksum_feed: i32,
}

impl Gamestate {
    /// Parse `CS_SERVERINFO` (configstring `0`) into an [`InfoString`].
    #[must_use]
    pub fn server_info(&self) -> InfoString {
        self.configstrings
            .get(&0)
            .map(|s| InfoString::parse(s))
            .unwrap_or_default()
    }

    /// Parse `CS_SYSTEMINFO` (configstring `1`) into an [`InfoString`].
    #[must_use]
    pub fn system_info(&self) -> InfoString {
        self.configstrings
            .get(&1)
            .map(|s| InfoString::parse(s))
            .unwrap_or_default()
    }

    /// Extract `etgold_profile` from `CS_SYSTEMINFO` (`Some(EtGoldNative)` or `Some(EtLegacy)`).
    #[must_use]
    pub fn protocol_profile(&self) -> Option<ProtocolProfile> {
        parse_systeminfo_profile(&self.system_info())
    }

    /// Extract `sv_serverid` from `CS_SYSTEMINFO` (`0` if absent).
    #[must_use]
    pub fn server_id(&self) -> i32 {
        self.system_info()
            .get("sv_serverid")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0)
    }

    /// Extract `sv_fps` from `CS_SYSTEMINFO` (defaults to `20`).
    #[must_use]
    pub fn sv_fps(&self) -> i32 {
        self.system_info()
            .get("sv_fps")
            .and_then(|s| s.parse::<i32>().ok())
            .filter(|&fps| fps > 0)
            .unwrap_or(20)
    }

    /// Returns `true` if `sv_pure` is enabled in `CS_SYSTEMINFO`.
    #[must_use]
    pub fn is_pure(&self) -> bool {
        self.system_info()
            .get("sv_pure")
            .and_then(|s| s.parse::<i32>().ok())
            .is_some_and(|v| v != 0)
    }

    /// Extract `(sv_paks, sv_pakNames)` from `CS_SYSTEMINFO`.
    #[must_use]
    pub fn pure_paks(&self) -> (Vec<i32>, Vec<String>) {
        let sys = self.system_info();
        let paks = sys
            .get("sv_paks")
            .map(|s| {
                s.split_whitespace()
                    .filter_map(|tok| tok.parse::<i32>().ok())
                    .collect()
            })
            .unwrap_or_default();
        let names = sys
            .get("sv_pakNames")
            .map(|s| s.split_whitespace().map(ToOwned::to_owned).collect())
            .unwrap_or_default();
        (paks, names)
    }

    /// Extract `sv_referencedPaks` checksums from `CS_SYSTEMINFO`.
    #[must_use]
    pub fn referenced_pak_checksums(&self) -> Vec<i32> {
        parse_i32_list(self.system_info().get("sv_referencedPaks"))
    }

    /// Extract the trimmed `mapname` from `CS_SERVERINFO`, if present and non-empty.
    #[must_use]
    pub fn map_name(&self) -> Option<String> {
        self.server_info()
            .get("mapname")
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToOwned::to_owned)
    }

    /// Apply this gamestate's `sv_pure` manifest, `sv_referencedPaks`, `mapname`, and
    /// `checksum_feed` directly to a [`Vfs`].
    pub fn apply_to_vfs(&self, vfs: &mut Vfs) {
        let sys = self.system_info();
        let is_pure = sys
            .get("sv_pure")
            .and_then(|s| s.parse::<i32>().ok())
            .is_some_and(|v| v != 0);
        let referenced = parse_i32_list(sys.get("sv_referencedPaks"));
        let map_name = self.map_name();
        if is_pure {
            let paks = parse_i32_list(sys.get("sv_paks"));
            if !paks.is_empty() {
                let names: Vec<String> = sys
                    .get("sv_pakNames")
                    .map(|s| s.split_whitespace().map(ToOwned::to_owned).collect())
                    .unwrap_or_default();
                vfs.set_pure_server_with_referenced(
                    self.checksum_feed as u32,
                    &paks,
                    &names,
                    &referenced,
                    map_name.as_deref(),
                );
                return;
            }
        }
        if !referenced.is_empty() || map_name.is_some() {
            vfs.set_unpure_server_scope(&referenced, map_name.as_deref());
        } else {
            vfs.clear_pure_server();
        }
    }

    /// Apply this demo gamestate's `sv_referencedPaks` and `mapname` to a [`Vfs`] in unpure
    /// scoped mode (activates referenced `dlcache` paks and excludes unrelated custom map paks
    /// without rejecting local stock paks on checksum differences).
    pub fn apply_demo_to_vfs(&self, vfs: &mut Vfs) {
        let referenced = self.referenced_pak_checksums();
        let map_name = self.map_name();
        if !referenced.is_empty() || map_name.is_some() {
            vfs.set_unpure_server_scope(&referenced, map_name.as_deref());
        } else {
            vfs.clear_pure_server();
        }
    }
}

fn parse_i32_list(raw: Option<&str>) -> Vec<i32> {
    raw.map(|s| {
        s.split_whitespace()
            .filter_map(|tok| tok.parse::<i32>().ok())
            .collect()
    })
    .unwrap_or_default()
}

/// A single UDP `svc_download` data block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadBlock {
    /// Zero-based sequential block number (`0` includes [`Self::total_size`]).
    pub block: u16,
    /// Total file size in bytes (present only on block `0`).
    pub total_size: Option<i32>,
    /// Block payload bytes (empty slice marks EOF).
    pub data: Vec<u8>,
}

impl DownloadBlock {
    /// Feed this `svc_download` block into an active [`UdpDownloadSession`].
    pub fn apply_to_session(
        &self,
        session: &mut UdpDownloadSession,
    ) -> Result<UdpBlockStatus, NetError> {
        Ok(session.receive_block(u32::from(self.block), &self.data)?)
    }
}

/// Decoded `svc_download` payload (UDP block, WWW redirect, or server download error).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadMessage {
    /// Legacy UDP block transfer (any block index other than `DLTYPE_WWW`).
    Block(DownloadBlock),
    /// ET `DLTYPE_WWW` (`block == -1`) HTTP redirect (`sv_wwwBaseURL`).
    WwwRedirect {
        /// Redirected relative path or fallback URL.
        url: String,
        /// Expected file size in bytes.
        size: i32,
        /// `DL_FLAG_*` bitmask.
        flags: i32,
    },
    /// Server reported a download error on block 0 (`size < 0`).
    Error(String),
}

/// Resolve the active [`ProtocolProfile`] when a `CS_SYSTEMINFO` [`InfoString`] arrives.
///
/// - Explicit `etgold_profile=native` switches to [`ProtocolProfile::EtGoldNative`].
/// - Explicit `etgold_profile=classic` switches to [`ProtocolProfile::EtLegacy`].
/// - Absent or unrecognized `etgold_profile` while currently in [`ProtocolProfile::EtGoldNative`]
///   reverts to [`ProtocolProfile::EtLegacy`] (matching Native -> Classic map changes where
///   `etgold_profile` is omitted from `CS_SYSTEMINFO`).
/// - Absent or unrecognized `etgold_profile` while in Classic (`Et260b` / `EtLegacy`) preserves
///   `current`.
#[must_use]
pub(crate) fn resolve_systeminfo_profile(
    current: ProtocolProfile,
    sys: &InfoString,
) -> ProtocolProfile {
    match parse_systeminfo_profile(sys) {
        Some(next) => next,
        None if current == ProtocolProfile::EtGoldNative => ProtocolProfile::EtLegacy,
        None => current,
    }
}

/// Individual decoded sub-message inside a server packet (`CL_ParseServerMessage`).
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ServerEvent {
    /// Full gamestate (`svc_gamestate`).
    Gamestate(Gamestate),
    /// Reliable server command string (`svc_serverCommand`).
    ServerCommand {
        /// Monotonic server command sequence number.
        sequence: i32,
        /// Command text (e.g. `cs ...`, `print ...`, `disconnect ...`), lossily decoded from
        /// `raw` for parsing and display.
        command: String,
        /// Exact command bytes as stored by `CL_ParseCommandString` (`clc.serverCommands`). They
        /// key `MSG_HashKey` and `CL_Netchan_Encode` against the server's raw copy, so they must
        /// not round-trip through UTF-8.
        raw: Vec<u8>,
    },
    /// Download chunk or WWW redirect (`svc_download`).
    Download(DownloadMessage),
    /// World snapshot (`svc_snapshot`).
    Snapshot(Snapshot),
}

/// Complete decoded server message packet.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerMessage {
    /// Client reliable command sequence acknowledged by the server.
    pub reliable_acknowledge: i32,
    /// Ordered events contained in this server message before `svc_EOF`.
    pub events: Vec<ServerEvent>,
}

/// Crate-internal variant of [`ServerEvent`] carrying shared [`Arc<Snapshot>`]s so internal
/// callers (demo scanning/clipping and `NetClient`) avoid unnecessary snapshot deep-clones.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SharedServerEvent {
    Gamestate(Gamestate),
    ServerCommand {
        sequence: i32,
        command: String,
        raw: Vec<u8>,
    },
    Download(DownloadMessage),
    Snapshot(Arc<Snapshot>),
}

/// Crate-internal variant of [`ServerMessage`] carrying [`SharedServerEvent`]s.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SharedServerMessage {
    pub(crate) reliable_acknowledge: i32,
    pub(crate) events: Vec<SharedServerEvent>,
}
