//! Protocol 84 server message parser (`svc_gamestate`, `svc_snapshot`, `svc_serverCommand`,
//! `svc_download`) and 32-entry delta snapshot history ring (`client/cl_parse.c`).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use etgold_cvar::InfoString;
use etgold_vfs::{UdpBlockStatus, UdpDownloadSession, Vfs};
use serde::{Deserialize, Serialize};

use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter};
#[cfg(test)]
use crate::protocol::{ENTITYNUM_NONE, GENTITYNUM_BITS};
use crate::protocol::{
    EntityState, MAX_CONFIGSTRINGS, MAX_GENTITIES, MAX_MAP_AREA_BYTES, NATIVE_MAX_GENTITIES,
    PACKET_BACKUP, PACKET_MASK, PlayerState, ProtocolProfile, SvcOp, read_delta_entity,
    read_delta_entity_opt, read_delta_playerstate, write_delta_entity, write_delta_playerstate,
};
use crate::systeminfo::{CS_SYSTEMINFO, parse_systeminfo_profile};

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

/// Stack-allocated inline portal visibility bitmask (`[u8; MAX_MAP_AREA_BYTES]` + `u8` length).
///
/// Avoids a per-snapshot heap allocation for the `<= 32`-byte Protocol 84 `areamask`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct InlineAreaMask {
    bytes: [u8; MAX_MAP_AREA_BYTES],
    len: u8,
}

impl InlineAreaMask {
    /// Create an empty inline area mask (`len == 0`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: [0u8; MAX_MAP_AREA_BYTES],
            len: 0,
        }
    }

    /// Construct from a slice, truncating to [`MAX_MAP_AREA_BYTES`] if longer.
    #[must_use]
    pub fn from_slice(src: &[u8]) -> Self {
        let len = src.len().min(MAX_MAP_AREA_BYTES);
        let mut bytes = [0u8; MAX_MAP_AREA_BYTES];
        bytes[..len].copy_from_slice(&src[..len]);
        Self {
            bytes,
            len: len as u8,
        }
    }

    /// Zero a stack buffer, invoke `fill` to populate area-mask bytes, and clamp the active length
    /// to [`MAX_MAP_AREA_BYTES`].
    #[must_use]
    pub fn from_writer(fill: impl FnOnce(&mut [u8; MAX_MAP_AREA_BYTES]) -> usize) -> Self {
        let mut mask = Self::new();
        mask.fill_with(fill);
        mask
    }

    /// Zero the inline buffer, invoke `fill` to populate area-mask bytes, and clamp the active
    /// length to [`MAX_MAP_AREA_BYTES`].
    pub fn fill_with(&mut self, fill: impl FnOnce(&mut [u8; MAX_MAP_AREA_BYTES]) -> usize) {
        self.bytes.fill(0);
        let len = fill(&mut self.bytes).min(MAX_MAP_AREA_BYTES);
        self.bytes[len..].fill(0);
        self.len = len as u8;
    }

    /// Borrow the active area-mask bytes.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len()]
    }

    /// Active byte length (`0..=MAX_MAP_AREA_BYTES`).
    #[must_use]
    pub const fn len(&self) -> usize {
        let len = self.len as usize;
        if len > MAX_MAP_AREA_BYTES {
            MAX_MAP_AREA_BYTES
        } else {
            len
        }
    }

    /// Returns `true` when the mask has zero bytes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Clear the area mask back to length 0.
    pub fn clear(&mut self) {
        self.bytes.fill(0);
        self.len = 0;
    }

    /// Read `len` area-mask bytes directly from `reader` without heap allocation.
    ///
    /// Returns [`NetError::Protocol`] when `len > MAX_MAP_AREA_BYTES`.
    pub fn read_from(&mut self, reader: &mut MsgReader<'_>, len: usize) -> Result<(), NetError> {
        if len > MAX_MAP_AREA_BYTES {
            return Err(NetError::Protocol(format!(
                "invalid snapshot area_mask length {len} (max {MAX_MAP_AREA_BYTES})"
            )));
        }
        reader.read_data_into(&mut self.bytes[..len])?;
        self.bytes[len..].fill(0);
        self.len = len as u8;
        Ok(())
    }
}

impl PartialEq for InlineAreaMask {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for InlineAreaMask {}

impl std::hash::Hash for InlineAreaMask {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl std::ops::Deref for InlineAreaMask {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[u8]> for InlineAreaMask {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl From<&[u8]> for InlineAreaMask {
    fn from(value: &[u8]) -> Self {
        Self::from_slice(value)
    }
}

impl From<Vec<u8>> for InlineAreaMask {
    fn from(value: Vec<u8>) -> Self {
        Self::from_slice(&value)
    }
}

impl PartialEq<[u8]> for InlineAreaMask {
    fn eq(&self, other: &[u8]) -> bool {
        self.as_slice() == other
    }
}

impl PartialEq<&[u8]> for InlineAreaMask {
    fn eq(&self, other: &&[u8]) -> bool {
        self.as_slice() == *other
    }
}

impl<const N: usize> PartialEq<[u8; N]> for InlineAreaMask {
    fn eq(&self, other: &[u8; N]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<Vec<u8>> for InlineAreaMask {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

/// Decoded world snapshot (`clSnapshot_t`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Server simulation time in milliseconds.
    pub server_time: i32,
    /// Netchan sequence number of the packet carrying this snapshot.
    pub message_num: i32,
    /// Sequence number of the reference snapshot (`-1` if uncompressed).
    pub delta_num: i32,
    /// Snapshot flags (`SNAPFLAG_*`).
    pub snap_flags: u8,
    /// Portal area visibility bitmask (`areamask`).
    pub area_mask: InlineAreaMask,
    /// Local player state.
    pub player_state: PlayerState,
    /// Visible entities sorted by ascending `number`.
    pub entities: Vec<EntityState>,
    /// Last server reliable command sequence active when this snapshot arrived.
    pub server_command_num: i32,
    /// `true` if the snapshot was uncompressed or delta-decoded from a valid prior snapshot.
    pub valid: bool,
}

/// Shared default entity baseline table (`MAX_GENTITIES` zeroed entries) so fresh or cleared
/// [`SnapshotHistory`] instances avoid allocating ~295 KiB until baselines are populated.
fn default_baselines() -> Arc<[EntityState]> {
    static EMPTY: OnceLock<Arc<[EntityState]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from(vec![EntityState::default(); MAX_GENTITIES])))
}

/// 32-entry circular snapshot history buffer (`PACKET_BACKUP = 32`) + flat entity baselines.
#[derive(Debug, Clone)]
pub struct SnapshotHistory {
    snapshots: Box<[Option<Arc<Snapshot>>]>,
    baselines: Arc<[EntityState]>,
    latest_message_num: i32,
}

impl Default for SnapshotHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotHistory {
    /// Create an empty 32-entry [`SnapshotHistory`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            snapshots: vec![None; PACKET_BACKUP].into_boxed_slice(),
            baselines: default_baselines(),
            latest_message_num: 0,
        }
    }

    /// Clear all stored snapshots and entity baselines.
    pub fn clear(&mut self) {
        self.snapshots.fill(None);
        self.baselines = default_baselines();
        self.latest_message_num = 0;
    }

    /// Populate the flat entity baseline table from a sparse map without cloning the map.
    ///
    /// Keeps the compact [`MAX_GENTITIES`] (`1024`) allocation for Classic games and grows on
    /// demand up to [`NATIVE_MAX_GENTITIES`] (`8192`) when native entity baselines are present.
    pub(crate) fn load_baselines(&mut self, baselines: &BTreeMap<u16, EntityState>) {
        let Some((&max_key, _)) = baselines.last_key_value() else {
            self.baselines = default_baselines();
            return;
        };
        let target_len = (usize::from(max_key) + 1).clamp(MAX_GENTITIES, NATIVE_MAX_GENTITIES);
        if let Some(slice) = Arc::get_mut(&mut self.baselines)
            && slice.len() >= target_len
            && (target_len > MAX_GENTITIES || slice.len() == MAX_GENTITIES)
        {
            slice.fill(EntityState::default());
            for (&num, &state) in baselines {
                if let Some(slot) = slice.get_mut(usize::from(num)) {
                    *slot = state;
                }
            }
        } else {
            let mut table = vec![EntityState::default(); target_len];
            for (&num, &state) in baselines {
                if let Some(slot) = table.get_mut(usize::from(num)) {
                    *slot = state;
                }
            }
            self.baselines = Arc::from(table);
        }
    }

    /// Clear snapshots and replace baselines in one step (reusing the flat buffer when unshared).
    pub(crate) fn reset_with_baselines(&mut self, baselines: &BTreeMap<u16, EntityState>) {
        self.snapshots.fill(None);
        self.latest_message_num = 0;
        self.load_baselines(baselines);
    }

    /// Replace entity baselines (typically called when a new [`Gamestate`] arrives).
    pub fn set_baselines(&mut self, baselines: BTreeMap<u16, EntityState>) {
        self.load_baselines(&baselines);
    }

    /// Borrow the flat `MAX_GENTITIES`-entry entity baselines table.
    #[must_use]
    pub fn baselines(&self) -> &[EntityState] {
        &self.baselines
    }

    /// Look up a valid cached snapshot by its exact `message_num`.
    #[must_use]
    pub fn get(&self, message_num: i32) -> Option<&Snapshot> {
        if message_num < 0 {
            return None;
        }
        let slot = self.snapshots[(message_num as usize) & PACKET_MASK].as_deref()?;
        if slot.valid && slot.message_num == message_num {
            Some(slot)
        } else {
            None
        }
    }

    /// Look up a valid cached snapshot by its exact `message_num` as a shared [`Arc`].
    #[must_use]
    pub fn get_arc(&self, message_num: i32) -> Option<Arc<Snapshot>> {
        if message_num < 0 {
            return None;
        }
        let slot = self.snapshots[(message_num as usize) & PACKET_MASK].as_ref()?;
        if slot.valid && slot.message_num == message_num {
            Some(Arc::clone(slot))
        } else {
            None
        }
    }

    /// Return the most recently recorded valid snapshot, if any.
    #[must_use]
    pub fn latest(&self) -> Option<&Snapshot> {
        if self.latest_message_num <= 0 {
            return None;
        }
        self.get(self.latest_message_num)
    }

    /// Record a valid snapshot into the 32-entry ring buffer, invalidating any skipped slots
    /// between the previous snapshot and `snap.message_num`.
    pub fn record(&mut self, snap: Snapshot) {
        if !snap.valid {
            return;
        }
        self.record_arc(Arc::new(snap));
    }

    /// Record a valid shared snapshot into the 32-entry ring buffer without deep-cloning it,
    /// invalidating any skipped slots between the previous snapshot and `snap.message_num`.
    pub fn record_arc(&mut self, snap: Arc<Snapshot>) {
        if !snap.valid {
            return;
        }
        // `i64` so untrusted message numbers near `i32::MIN` / `i32::MAX` cannot overflow.
        let new_msg = i64::from(snap.message_num);
        let mut old_msg = i64::from(self.latest_message_num) + 1;
        if new_msg - old_msg >= PACKET_BACKUP as i64 {
            old_msg = new_msg - (PACKET_BACKUP as i64 - 1);
        }
        while old_msg < new_msg {
            if old_msg >= 0 {
                let idx = (old_msg as usize) & PACKET_MASK;
                self.snapshots[idx] = None;
            }
            old_msg += 1;
        }
        let msg_num = snap.message_num;
        self.snapshots[(msg_num as usize) & PACKET_MASK] = Some(snap);
        self.latest_message_num = msg_num;
    }

    /// Parse an `svc_snapshot` body from `reader`, delta-reconstructing against the ring buffer
    /// and baselines (`CL_ParseSnapshot` + `CL_ParsePacketEntities`), and return it in a shared
    /// [`Arc`] so recording into the history ring does not deep-clone the snapshot.
    pub fn parse_snapshot_arc(
        &mut self,
        reader: &mut MsgReader<'_>,
        message_num: i32,
        server_command_num: i32,
        profile: ProtocolProfile,
    ) -> Result<Arc<Snapshot>, NetError> {
        let server_time = reader.read_long()?;
        let delta_byte = i32::from(reader.read_byte()?);
        let delta_num = if delta_byte == 0 {
            -1
        } else {
            // Saturates to a non-positive (uncompressed) delta near `i32::MIN`.
            message_num.saturating_sub(delta_byte)
        };
        let snap_flags = reader.read_byte()?;

        let (valid, area_mask, player_state, entities) = {
            let (old_snap, valid) = if delta_num <= 0 {
                (None, true)
            } else {
                match self.get(delta_num) {
                    Some(prev) => (Some(prev), true),
                    None => (None, false),
                }
            };

            let area_len = usize::from(reader.read_byte()?);
            let mut area_mask = InlineAreaMask::new();
            area_mask.read_from(reader, area_len)?;

            let player_state =
                read_delta_playerstate(reader, old_snap.map(|s| &s.player_state), profile)?;

            let entities = parse_packet_entities_with(
                reader,
                old_snap.map(|s| s.entities.as_slice()),
                |num| self.baselines.get(num as usize),
                profile,
            )?;

            (valid, area_mask, player_state, entities)
        };

        let snap = Arc::new(Snapshot {
            server_time,
            message_num,
            delta_num,
            snap_flags,
            area_mask,
            player_state,
            entities,
            server_command_num,
            valid,
        });

        if snap.valid {
            self.record_arc(Arc::clone(&snap));
        }

        Ok(snap)
    }

    /// Parse an `svc_snapshot` body from `reader`, delta-reconstructing against the ring buffer
    /// and baselines (`CL_ParseSnapshot` + `CL_ParsePacketEntities`).
    pub fn parse_snapshot(
        &mut self,
        reader: &mut MsgReader<'_>,
        message_num: i32,
        server_command_num: i32,
        profile: ProtocolProfile,
    ) -> Result<Snapshot, NetError> {
        self.parse_snapshot_arc(reader, message_num, server_command_num, profile)
            .map(Arc::unwrap_or_clone)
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

/// Maximum number of top-level events decoded from a single server message.
const MAX_EVENTS_PER_MSG: usize = 256;

/// Parse a full descrambled server message payload (`CL_ParseServerMessage`), sharing decoded
/// snapshots via [`Arc`] with `history`.
pub(crate) fn parse_server_message_shared(
    reader: &mut MsgReader<'_>,
    message_num: i32,
    server_command_sequence: &mut i32,
    history: &mut SnapshotHistory,
    profile: ProtocolProfile,
) -> Result<SharedServerMessage, NetError> {
    let mut active_profile = profile;
    reader.set_bitstream();
    reader.set_strip_high_ascii(active_profile.strip_high_ascii());

    let reliable_acknowledge = reader.read_long()?;
    let mut events = Vec::new();
    let mut seen_gamestate = false;
    let mut seen_snapshot = false;

    loop {
        if reader.is_eof() {
            return Err(NetError::UnexpectedEof("read past end of server message"));
        }

        let op_byte = reader.read_byte()?;
        let op = SvcOp::from_u8(op_byte).ok_or_else(|| {
            NetError::Protocol(format!("unknown server message opcode {op_byte}"))
        })?;

        match op {
            SvcOp::Eof => break,
            SvcOp::Nop => {}
            SvcOp::Gamestate => {
                if seen_gamestate {
                    return Err(NetError::Protocol(
                        "server message contains multiple svc_gamestate opcodes".to_owned(),
                    ));
                }
                if events.len() >= MAX_EVENTS_PER_MSG {
                    return Err(NetError::Protocol(format!(
                        "server message exceeds maximum of {MAX_EVENTS_PER_MSG} events"
                    )));
                }
                seen_gamestate = true;
                let gs = parse_gamestate(reader, active_profile)?;
                if gs.configstrings.contains_key(&CS_SYSTEMINFO) {
                    active_profile = resolve_systeminfo_profile(active_profile, &gs.system_info());
                    reader.set_strip_high_ascii(active_profile.strip_high_ascii());
                }
                *server_command_sequence = gs.server_command_sequence;
                history.reset_with_baselines(&gs.baselines);
                events.push(SharedServerEvent::Gamestate(gs));
            }
            SvcOp::ServerCommand => {
                let seq = reader.read_long()?;
                let raw = reader.read_string_bytes()?;
                if seq > *server_command_sequence {
                    if events.len() >= MAX_EVENTS_PER_MSG {
                        return Err(NetError::Protocol(format!(
                            "server message exceeds maximum of {MAX_EVENTS_PER_MSG} events"
                        )));
                    }
                    *server_command_sequence = seq;
                    events.push(SharedServerEvent::ServerCommand {
                        sequence: seq,
                        command: etgold_vfs::decode_et_wire_text(&raw).into_owned(),
                        raw,
                    });
                }
            }
            SvcOp::Download => {
                if events.len() >= MAX_EVENTS_PER_MSG {
                    return Err(NetError::Protocol(format!(
                        "server message exceeds maximum of {MAX_EVENTS_PER_MSG} events"
                    )));
                }
                let dl = parse_download(reader)?;
                events.push(SharedServerEvent::Download(dl));
            }
            SvcOp::Snapshot => {
                if seen_snapshot {
                    return Err(NetError::Protocol(
                        "duplicate svc_snapshot in server message".to_owned(),
                    ));
                }
                if events.len() >= MAX_EVENTS_PER_MSG {
                    return Err(NetError::Protocol(format!(
                        "server message exceeds maximum of {MAX_EVENTS_PER_MSG} events"
                    )));
                }
                seen_snapshot = true;
                let snap = history.parse_snapshot_arc(
                    reader,
                    message_num,
                    *server_command_sequence,
                    active_profile,
                )?;
                events.push(SharedServerEvent::Snapshot(snap));
            }
            SvcOp::Bad | SvcOp::Configstring | SvcOp::Baseline => {
                return Err(NetError::Protocol(format!(
                    "unexpected top-level server opcode {op:?}"
                )));
            }
        }
    }

    Ok(SharedServerMessage {
        reliable_acknowledge,
        events,
    })
}

/// Parse a full descrambled server message payload (`CL_ParseServerMessage`).
pub fn parse_server_message(
    reader: &mut MsgReader<'_>,
    message_num: i32,
    server_command_sequence: &mut i32,
    history: &mut SnapshotHistory,
    profile: ProtocolProfile,
) -> Result<ServerMessage, NetError> {
    let shared = parse_server_message_shared(
        reader,
        message_num,
        server_command_sequence,
        history,
        profile,
    )?;
    let events = shared
        .events
        .into_iter()
        .map(|ev| match ev {
            SharedServerEvent::Gamestate(gs) => ServerEvent::Gamestate(gs),
            SharedServerEvent::ServerCommand {
                sequence,
                command,
                raw,
            } => ServerEvent::ServerCommand {
                sequence,
                command,
                raw,
            },
            SharedServerEvent::Download(dl) => ServerEvent::Download(dl),
            SharedServerEvent::Snapshot(snap) => ServerEvent::Snapshot(Arc::unwrap_or_clone(snap)),
        })
        .collect();
    Ok(ServerMessage {
        reliable_acknowledge: shared.reliable_acknowledge,
        events,
    })
}

/// Parse an `svc_gamestate` body after its opcode byte (`CL_ParseGamestate`).
pub fn parse_gamestate(
    reader: &mut MsgReader<'_>,
    profile: ProtocolProfile,
) -> Result<Gamestate, NetError> {
    let server_command_sequence = reader.read_long()?;
    let mut configstrings = BTreeMap::new();
    let mut baselines = BTreeMap::new();
    let null_state = EntityState::default();
    let mut active_profile = profile;

    loop {
        let cmd_byte = reader.read_byte()?;
        let op = SvcOp::from_u8(cmd_byte)
            .ok_or_else(|| NetError::Protocol(format!("bad gamestate sub-opcode {cmd_byte}")))?;

        match op {
            SvcOp::Eof => break,
            SvcOp::Configstring => {
                let idx = reader.read_short()?;
                if idx < 0 || (idx as usize) >= MAX_CONFIGSTRINGS {
                    return Err(NetError::Protocol(format!(
                        "configstring index out of range: {idx}"
                    )));
                }
                let val = reader.read_big_string()?;
                let key = idx as u16;
                if key == CS_SYSTEMINFO {
                    let sys = InfoString::parse(&val);
                    active_profile = resolve_systeminfo_profile(active_profile, &sys);
                    reader.set_strip_high_ascii(active_profile.strip_high_ascii());
                }
                configstrings.insert(key, val);
            }
            SvcOp::Baseline => {
                let newnum = reader.read_bits(active_profile.entity_num_bits())?;
                if newnum < 0 || (newnum as usize) >= active_profile.max_gentities() {
                    return Err(NetError::Protocol(format!(
                        "baseline entity number out of range: {newnum}"
                    )));
                }
                let state = read_delta_entity(reader, &null_state, newnum, active_profile)?;
                baselines.insert(newnum as u16, state);
            }
            _ => {
                return Err(NetError::Protocol(format!(
                    "unexpected gamestate sub-opcode {op:?}"
                )));
            }
        }
    }

    let client_num = reader.read_long()?;
    let checksum_feed = reader.read_long()?;

    Ok(Gamestate {
        server_command_sequence,
        configstrings,
        baselines,
        client_num,
        checksum_feed,
    })
}

/// Parse an `svc_download` body after its opcode byte (`CL_ParseDownload`).
pub fn parse_download(reader: &mut MsgReader<'_>) -> Result<DownloadMessage, NetError> {
    let block_raw = reader.read_short()?;

    if block_raw == DLTYPE_WWW {
        let url = reader.read_string()?;
        let size = reader.read_long()?;
        let flags = reader.read_long()?;
        return Ok(DownloadMessage::WwwRedirect { url, size, flags });
    }

    // `SV_WriteDownloadToClient` writes its `int` block counter as a 16-bit short: past -1
    // (`DLTYPE_WWW`) the index is unsigned, so `.pk3`s beyond 32,768 blocks stay in sequence.
    let block = block_raw as u16;
    let total_size = if block == 0 {
        let size = reader.read_long()?;
        if size < 0 {
            let err_msg = reader.read_string()?;
            return Ok(DownloadMessage::Error(err_msg));
        }
        Some(size)
    } else {
        None
    };

    let chunk_size = reader.read_short()?;
    if chunk_size < 0 || (chunk_size as usize) > MAX_MSGLEN {
        return Err(NetError::Protocol(format!(
            "invalid svc_download chunk size {chunk_size}"
        )));
    }
    let data = reader.read_data(chunk_size as usize)?;

    Ok(DownloadMessage::Block(DownloadBlock {
        block,
        total_size,
        data,
    }))
}

/// Parse the delta-encoded entity list of an `svc_snapshot` (`CL_ParsePacketEntities`).
pub fn parse_packet_entities(
    reader: &mut MsgReader<'_>,
    old_entities: Option<&[EntityState]>,
    baselines: &BTreeMap<u16, EntityState>,
    profile: ProtocolProfile,
) -> Result<Vec<EntityState>, NetError> {
    parse_packet_entities_with(
        reader,
        old_entities,
        |num| baselines.get(&(num as u16)),
        profile,
    )
}

fn parse_packet_entities_with<'a>(
    reader: &mut MsgReader<'_>,
    old_entities: Option<&[EntityState]>,
    baseline_for: impl Fn(i32) -> Option<&'a EntityState>,
    profile: ProtocolProfile,
) -> Result<Vec<EntityState>, NetError> {
    let old_slice = old_entities.unwrap_or(&[]);
    let mut old_index = 0usize;
    let mut out = Vec::with_capacity(old_slice.len());
    let default_baseline = EntityState::default();
    let max_gentities = profile.max_gentities();
    let max_gentities_i32 = max_gentities as i32;
    let entity_num_bits = profile.entity_num_bits();
    let entitynum_none = profile.entitynum_none();

    let next_old_num =
        |idx: usize| -> i32 { old_slice.get(idx).map_or(max_gentities_i32, |e| e.number) };

    let mut old_num = next_old_num(old_index);
    let mut last_new_num = -1i32;

    loop {
        let new_num = reader.read_bits(entity_num_bits)?;
        if new_num >= entitynum_none {
            break;
        }
        if reader.is_eof() {
            return Err(NetError::UnexpectedEof(
                "parse_packet_entities: end of message",
            ));
        }
        // Servers emit entity numbers strictly ascending; repeats or reordering would let a
        // hostile packet amplify memory (thousands of 12-bit records) and break the merge.
        if new_num <= last_new_num {
            return Err(NetError::Protocol(format!(
                "parse_packet_entities: entity {new_num} not after {last_new_num}"
            )));
        }
        last_new_num = new_num;
        if out.len() >= max_gentities {
            return Err(NetError::Protocol(
                "parse_packet_entities: too many entities".to_owned(),
            ));
        }

        while old_num < new_num {
            out.push(old_slice[old_index]);
            old_index += 1;
            old_num = next_old_num(old_index);
        }

        if old_num == new_num {
            if let Some(state) =
                read_delta_entity_opt(reader, &old_slice[old_index], new_num, profile)?
            {
                out.push(state);
            }
            old_index += 1;
            old_num = next_old_num(old_index);
        } else {
            let base = baseline_for(new_num).unwrap_or(&default_baseline);
            if let Some(state) = read_delta_entity_opt(reader, base, new_num, profile)? {
                out.push(state);
            }
        }
    }

    while old_index < old_slice.len() {
        out.push(old_slice[old_index]);
        old_index += 1;
    }

    Ok(out)
}

/// Write a complete `svc_gamestate` message (including the leading `SvcOp::Gamestate` opcode).
pub fn write_gamestate(
    writer: &mut MsgWriter,
    gs: &Gamestate,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    let null_state = EntityState::default();
    writer.write_byte(SvcOp::Gamestate as u8)?;
    writer.write_long(gs.server_command_sequence)?;

    for (&idx, val) in &gs.configstrings {
        writer.write_byte(SvcOp::Configstring as u8)?;
        writer.write_short(idx as i16)?;
        writer.write_big_string(val)?;
    }

    for (&num, ent) in &gs.baselines {
        writer.write_byte(SvcOp::Baseline as u8)?;
        let mut with_num = *ent;
        with_num.number = i32::from(num);
        write_delta_entity(writer, &null_state, Some(&with_num), true, profile)?;
    }

    writer.write_byte(SvcOp::Eof as u8)?;
    writer.write_long(gs.client_num)?;
    writer.write_long(gs.checksum_feed)?;
    Ok(())
}

/// Write an `svc_download` block (including the leading `SvcOp::Download` opcode).
pub fn write_download_block(writer: &mut MsgWriter, block: &DownloadBlock) -> Result<(), NetError> {
    writer.write_byte(SvcOp::Download as u8)?;
    writer.write_short(block.block as i16)?;
    if block.block == 0 {
        writer.write_long(block.total_size.unwrap_or(block.data.len() as i32))?;
    }
    writer.write_short(block.data.len() as i16)?;
    writer.write_data(&block.data)?;
    Ok(())
}

/// Write an `svc_snapshot` (including the leading `SvcOp::Snapshot` opcode), delta-encoded from
/// `old_snap` (or uncompressed when `old_snap` is `None`).
pub fn write_snapshot(
    writer: &mut MsgWriter,
    snap: &Snapshot,
    old_snap: Option<&Snapshot>,
    baselines: &BTreeMap<u16, EntityState>,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    write_snapshot_with(
        writer,
        snap,
        old_snap,
        |num| baselines.get(&(num as u16)),
        profile,
    )
}

/// Write an `svc_snapshot` using a flat `MAX_GENTITIES`-indexed entity baseline slice (`O(1)`
/// lookup, zero `BTreeMap` cloning).
pub fn write_snapshot_with_slice(
    writer: &mut MsgWriter,
    snap: &Snapshot,
    old_snap: Option<&Snapshot>,
    baselines: &[EntityState],
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    write_snapshot_with(
        writer,
        snap,
        old_snap,
        |num| baselines.get(num as usize),
        profile,
    )
}

fn write_snapshot_with<'a>(
    writer: &mut MsgWriter,
    snap: &Snapshot,
    old_snap: Option<&Snapshot>,
    baseline_for: impl Fn(i32) -> Option<&'a EntityState>,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    writer.write_byte(SvcOp::Snapshot as u8)?;
    writer.write_long(snap.server_time)?;

    let delta_byte: u8 = match old_snap {
        Some(old) if snap.message_num > old.message_num => {
            let diff = i64::from(snap.message_num) - i64::from(old.message_num);
            u8::try_from(diff).unwrap_or(0)
        }
        _ => 0,
    };
    writer.write_byte(delta_byte)?;
    writer.write_byte(snap.snap_flags)?;

    writer.write_byte(snap.area_mask.len() as u8)?;
    writer.write_data(&snap.area_mask)?;

    write_delta_playerstate(
        writer,
        old_snap.map(|o| &o.player_state),
        &snap.player_state,
        profile,
    )?;

    // Emit packet entities delta merge (`SV_EmitPacketEntities`).
    let old_ents = old_snap.map_or(&[][..], |o| o.entities.as_slice());
    let new_ents = snap.entities.as_slice();
    let default_baseline = EntityState::default();
    let entity_num_bits = profile.entity_num_bits();
    let entitynum_none = profile.entitynum_none();
    for ent in new_ents {
        if ent.number < 0 || ent.number >= entitynum_none {
            return Err(NetError::Protocol(format!(
                "write_snapshot: entity number {} out of range for {profile:?}",
                ent.number
            )));
        }
    }
    let mut old_idx = 0usize;
    let mut new_idx = 0usize;

    while old_idx < old_ents.len() || new_idx < new_ents.len() {
        let old_num = old_ents.get(old_idx).map_or(i32::MAX, |e| e.number);
        let new_num = new_ents.get(new_idx).map_or(i32::MAX, |e| e.number);

        if new_num == old_num {
            write_delta_entity(
                writer,
                &old_ents[old_idx],
                Some(&new_ents[new_idx]),
                false,
                profile,
            )?;
            old_idx += 1;
            new_idx += 1;
        } else if new_num < old_num {
            let base = baseline_for(new_num).unwrap_or(&default_baseline);
            write_delta_entity(writer, base, Some(&new_ents[new_idx]), true, profile)?;
            new_idx += 1;
        } else {
            write_delta_entity(writer, &old_ents[old_idx], None, true, profile)?;
            old_idx += 1;
        }
    }

    writer.write_bits(entitynum_none, entity_num_bits)?;
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod native_tests {
    use glam::Vec3;

    use super::*;
    use crate::protocol::{NATIVE_ENTITYNUM_NONE, Trajectory, TrajectoryType};

    fn make_entity(number: i32, e_type: i32, origin: Vec3) -> EntityState {
        EntityState {
            number,
            e_type,
            pos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_type_raw: TrajectoryType::Stationary.as_i32(),
                tr_base: origin,
                ..Trajectory::default()
            },
            ..EntityState::default()
        }
    }

    #[test]
    fn etgold_native_gamestate_and_snapshot_roundtrip_13bit_entities() {
        let native = ProtocolProfile::EtGoldNative;

        let mut configstrings = BTreeMap::new();
        configstrings.insert(0, r"\mapname\goldrush_xl\sv_maxclients\128".to_owned());
        configstrings.insert(1, r"\sv_serverid\99\etgold_profile\native".to_owned());

        let mut baselines = BTreeMap::new();
        let base_5000 = make_entity(5000, 1, Vec3::new(1024.0, -512.0, 64.0));
        let base_8190 = make_entity(8190, 2, Vec3::new(-2048.0, 4096.0, 128.0));
        baselines.insert(5000, base_5000);
        baselines.insert(8190, base_8190);

        let gs = Gamestate {
            server_command_sequence: 12,
            configstrings,
            baselines: baselines.clone(),
            client_num: 127,
            checksum_feed: 0x1234_5678,
        };

        let mut w_gs = MsgWriter::new(MAX_MSGLEN);
        w_gs.write_long(0).unwrap();
        write_gamestate(&mut w_gs, &gs, native).unwrap();
        w_gs.write_byte(SvcOp::Eof as u8).unwrap();
        let gs_bytes = w_gs.into_bytes();

        let mut history = SnapshotHistory::new();
        let mut cmd_seq = 0;
        let parsed_gs_msg = parse_server_message(
            &mut MsgReader::new(&gs_bytes),
            1,
            &mut cmd_seq,
            &mut history,
            native,
        )
        .unwrap();
        assert_eq!(parsed_gs_msg.events, vec![ServerEvent::Gamestate(gs)]);
        assert_eq!(history.baselines().len(), 8191);
        assert_eq!(history.baselines()[5000], base_5000);
        assert_eq!(history.baselines()[8190], base_8190);

        // Snapshot 1 (uncompressed) carrying entities #127, #5000, and #8190.
        let ent_127 = make_entity(127, 1, Vec3::new(16.0, 32.0, 0.0));
        let ent_5000_moved = make_entity(5000, 1, Vec3::new(1040.0, -512.0, 64.0));
        let snap1 = Snapshot {
            server_time: 1000,
            message_num: 2,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0xFF]),
            player_state: PlayerState {
                client_num: 127,
                ground_entity_num: NATIVE_ENTITYNUM_NONE,
                ..PlayerState::default()
            },
            entities: vec![ent_127, ent_5000_moved, base_8190],
            server_command_num: 12,
            valid: true,
        };

        let mut w_s1 = MsgWriter::new(MAX_MSGLEN);
        w_s1.write_long(0).unwrap();
        write_snapshot(&mut w_s1, &snap1, None, &baselines, native).unwrap();
        w_s1.write_byte(SvcOp::Eof as u8).unwrap();
        let s1_bytes = w_s1.into_bytes();

        let parsed_s1 = parse_server_message(
            &mut MsgReader::new(&s1_bytes),
            2,
            &mut cmd_seq,
            &mut history,
            native,
        )
        .unwrap();
        assert_eq!(parsed_s1.events, vec![ServerEvent::Snapshot(snap1.clone())]);

        // Snapshot 2 (delta from snap1) updates #5000 and removes #8190.
        let ent_5000_s2 = make_entity(5000, 1, Vec3::new(1056.0, -500.0, 64.0));
        let snap2 = Snapshot {
            server_time: 1050,
            message_num: 3,
            delta_num: 2,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0xFF]),
            player_state: snap1.player_state.clone(),
            entities: vec![ent_127, ent_5000_s2],
            server_command_num: 12,
            valid: true,
        };

        let mut w_s2 = MsgWriter::new(MAX_MSGLEN);
        w_s2.write_long(0).unwrap();
        write_snapshot(&mut w_s2, &snap2, Some(&snap1), &baselines, native).unwrap();
        w_s2.write_byte(SvcOp::Eof as u8).unwrap();
        let s2_bytes = w_s2.into_bytes();

        let parsed_s2 = parse_server_message(
            &mut MsgReader::new(&s2_bytes),
            3,
            &mut cmd_seq,
            &mut history,
            native,
        )
        .unwrap();
        assert_eq!(parsed_s2.events, vec![ServerEvent::Snapshot(snap2)]);
    }

    #[test]
    fn classic_profiles_remain_10bit_exact_and_reject_native_indices() {
        let mut baselines = BTreeMap::new();
        baselines.insert(42, make_entity(42, 1, Vec3::new(10.0, 20.0, 30.0)));
        let gs = Gamestate {
            server_command_sequence: 1,
            baselines: baselines.clone(),
            client_num: 3,
            checksum_feed: 7,
            ..Gamestate::default()
        };

        for classic in [ProtocolProfile::Et260b, ProtocolProfile::EtLegacy] {
            let mut w = MsgWriter::new(MAX_MSGLEN);
            write_gamestate(&mut w, &gs, classic).unwrap();
            let bytes = w.into_bytes();
            let mut r = MsgReader::new(&bytes);
            assert_eq!(r.read_byte().unwrap(), SvcOp::Gamestate as u8);
            let parsed = parse_gamestate(&mut r, classic).unwrap();
            assert_eq!(parsed, gs);

            // Snapshot baseline slice stays compact (MAX_GENTITIES = 1024) for classic.
            let mut history = SnapshotHistory::new();
            history.reset_with_baselines(&parsed.baselines);
            assert_eq!(history.baselines().len(), MAX_GENTITIES);

            // Out-of-range classic entity #5000 fails to serialize.
            let bad_snap = Snapshot {
                server_time: 100,
                message_num: 1,
                entities: vec![make_entity(5000, 1, Vec3::ZERO)],
                valid: true,
                ..Snapshot::default()
            };
            let mut w_bad = MsgWriter::new(MAX_MSGLEN);
            assert!(matches!(
                write_snapshot(&mut w_bad, &bad_snap, None, &baselines, classic),
                Err(NetError::Protocol(_))
            ));
        }
    }

    #[test]
    fn parse_gamestate_switches_classic_to_native_and_back_from_systeminfo() {
        // 1. Classic client receives a Native gamestate (`etgold_profile=native`) + Native snapshot
        //    in the same server message: `parse_gamestate` switches BEFORE decoding 13-bit
        //    baselines, and `parse_server_message` uses Native for the trailing snapshot too.
        let mut native_cs = BTreeMap::new();
        native_cs.insert(0, r"\mapname\xl_arena".to_owned());
        native_cs.insert(1, r"\sv_serverid\42\etgold_profile\native".to_owned());

        let mut native_baselines = BTreeMap::new();
        let base_5000 = make_entity(5000, 1, Vec3::new(100.0, 200.0, 300.0));
        let base_8190 = make_entity(8190, 2, Vec3::new(-50.0, 25.0, 10.0));
        native_baselines.insert(5000, base_5000);
        native_baselines.insert(8190, base_8190);

        let native_gs = Gamestate {
            server_command_sequence: 5,
            configstrings: native_cs,
            baselines: native_baselines.clone(),
            client_num: 96,
            checksum_feed: 0x55AA_1234,
        };
        let native_snap = Snapshot {
            server_time: 2000,
            message_num: 1,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0xFF]),
            player_state: PlayerState {
                client_num: 96,
                ground_entity_num: NATIVE_ENTITYNUM_NONE,
                ..PlayerState::default()
            },
            entities: vec![base_5000, base_8190],
            server_command_num: 5,
            valid: true,
        };

        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.write_long(0).unwrap();
        write_gamestate(&mut w, &native_gs, ProtocolProfile::EtGoldNative).unwrap();
        write_snapshot(
            &mut w,
            &native_snap,
            None,
            &native_baselines,
            ProtocolProfile::EtGoldNative,
        )
        .unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        let bytes = w.into_bytes();

        let mut history = SnapshotHistory::new();
        let mut cmd_seq = 0;
        let parsed = parse_server_message(
            &mut MsgReader::new(&bytes),
            1,
            &mut cmd_seq,
            &mut history,
            ProtocolProfile::EtLegacy,
        )
        .unwrap();
        assert_eq!(
            parsed.events,
            vec![
                ServerEvent::Gamestate(native_gs),
                ServerEvent::Snapshot(native_snap),
            ]
        );

        // 2. Native client transitions back to Classic when `CS_SYSTEMINFO` omits `etgold_profile`
        //    OR sets `etgold_profile=classic`: 10-bit baselines decode cleanly.
        for sysinfo in [
            r"\sv_serverid\43\sv_fps\20",
            r"\sv_serverid\44\etgold_profile\classic",
        ] {
            let mut cs = BTreeMap::new();
            cs.insert(1, sysinfo.to_owned());
            let mut classic_baselines = BTreeMap::new();
            classic_baselines.insert(42, make_entity(42, 1, Vec3::new(1.0, 2.0, 3.0)));
            let classic_gs = Gamestate {
                server_command_sequence: 7,
                configstrings: cs,
                baselines: classic_baselines,
                client_num: 3,
                checksum_feed: 99,
            };

            let mut wc = MsgWriter::new(MAX_MSGLEN);
            write_gamestate(&mut wc, &classic_gs, ProtocolProfile::EtLegacy).unwrap();
            let cbytes = wc.into_bytes();
            let mut r = MsgReader::new(&cbytes);
            assert_eq!(r.read_byte().unwrap(), SvcOp::Gamestate as u8);
            let decoded = parse_gamestate(&mut r, ProtocolProfile::EtGoldNative).unwrap();
            assert_eq!(decoded, classic_gs);
        }
    }

    #[test]
    fn write_snapshot_with_slice_matches_btreemap_and_inline_area_mask() {
        let mut baselines_map = BTreeMap::new();
        let b42 = make_entity(42, 1, Vec3::new(16.0, 32.0, 48.0));
        let b5000 = make_entity(5000, 2, Vec3::new(-16.0, 64.0, 0.0));
        baselines_map.insert(42, b42);
        baselines_map.insert(5000, b5000);

        let mut flat = vec![EntityState::default(); NATIVE_MAX_GENTITIES];
        flat[42] = b42;
        flat[5000] = b5000;

        let mask = InlineAreaMask::from_slice(&[0xFF, 0x0F]);
        assert_eq!(mask.len(), 2);
        assert!(!mask.is_empty());
        assert_eq!(mask.as_slice(), &[0xFF, 0x0F]);

        let snap = Snapshot {
            server_time: 1050,
            message_num: 4,
            delta_num: -1,
            snap_flags: 0,
            area_mask: mask,
            player_state: PlayerState {
                client_num: 7,
                ..PlayerState::default()
            },
            entities: vec![
                make_entity(42, 1, Vec3::new(20.0, 32.0, 48.0)),
                make_entity(5000, 2, Vec3::new(-16.0, 64.0, 0.0)),
            ],
            server_command_num: 1,
            valid: true,
        };

        let mut w_map = MsgWriter::new(MAX_MSGLEN);
        write_snapshot(
            &mut w_map,
            &snap,
            None,
            &baselines_map,
            ProtocolProfile::EtGoldNative,
        )
        .unwrap();

        let mut w_slice = MsgWriter::new(MAX_MSGLEN);
        write_snapshot_with_slice(
            &mut w_slice,
            &snap,
            None,
            &flat,
            ProtocolProfile::EtGoldNative,
        )
        .unwrap();

        assert_eq!(w_map.as_bytes(), w_slice.as_bytes());
    }

    #[test]
    fn inline_area_mask_reads_from_msg_reader_and_clears_without_alloc() {
        let mut w = MsgWriter::new(64);
        w.write_data(&[0xFF, 0x0F, 0xA5]).unwrap();
        let bytes = w.into_bytes();

        let mut r = MsgReader::new(&bytes);
        let mut mask = InlineAreaMask::new();
        mask.read_from(&mut r, 3).unwrap();
        assert_eq!(mask.len(), 3);
        assert_eq!(&*mask, &[0xFF, 0x0F, 0xA5]);

        mask.clear();
        assert!(mask.is_empty());
        assert_eq!(mask.as_slice(), &[]);

        let mut r_over = MsgReader::new(&bytes);
        assert!(matches!(
            mask.read_from(&mut r_over, MAX_MAP_AREA_BYTES + 1),
            Err(NetError::Protocol(_))
        ));

        let written = InlineAreaMask::from_writer(|buf| {
            buf[0] = 0xAA;
            buf[1] = 0x55;
            buf[2] = 0xFF; // beyond returned len; must be cleared
            2
        });
        assert_eq!(written, InlineAreaMask::from_slice(&[0xAA, 0x55]));
        assert_eq!(written, [0xAA, 0x55]);
    }
}
