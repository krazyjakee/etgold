//! Protocol 84 server message parser (`svc_gamestate`, `svc_snapshot`, `svc_serverCommand`,
//! `svc_download`) and 32-entry delta snapshot history ring (`client/cl_parse.c`).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use etgold_cvar::InfoString;
use etgold_vfs::{UdpBlockStatus, UdpDownloadSession, Vfs};
use serde::{Deserialize, Serialize};

use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter};
use crate::protocol::{
    ENTITYNUM_NONE, EntityState, GENTITYNUM_BITS, MAX_CONFIGSTRINGS, MAX_GENTITIES,
    MAX_MAP_AREA_BYTES, PACKET_BACKUP, PACKET_MASK, PlayerState, ProtocolProfile, SvcOp,
    read_delta_entity, read_delta_entity_opt, read_delta_playerstate, write_delta_entity,
    write_delta_playerstate,
};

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
    /// Entity baselines keyed by entity index (`0..1024`).
    pub baselines: BTreeMap<u16, EntityState>,
    /// Local client slot number (`0..63`).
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
    pub area_mask: Vec<u8>,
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
    pub(crate) fn load_baselines(&mut self, baselines: &BTreeMap<u16, EntityState>) {
        if baselines.is_empty() {
            self.baselines = default_baselines();
            return;
        }
        if let Some(slice) = Arc::get_mut(&mut self.baselines) {
            slice.fill(EntityState::default());
            for (&num, &state) in baselines {
                if let Some(slot) = slice.get_mut(usize::from(num)) {
                    *slot = state;
                }
            }
        } else {
            let mut table = vec![EntityState::default(); MAX_GENTITIES];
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

    /// Return the most recently recorded valid snapshot as a shared [`Arc`], if any.
    #[must_use]
    pub fn latest_arc(&self) -> Option<Arc<Snapshot>> {
        if self.latest_message_num <= 0 {
            return None;
        }
        self.get_arc(self.latest_message_num)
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
            if area_len > MAX_MAP_AREA_BYTES {
                return Err(NetError::Protocol(format!(
                    "invalid snapshot area_mask length {area_len} (max {MAX_MAP_AREA_BYTES})"
                )));
            }
            let area_mask = reader.read_data(area_len)?;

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
    reader.set_bitstream();
    reader.set_strip_high_ascii(profile.strip_high_ascii());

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
                let gs = parse_gamestate(reader, profile)?;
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
                        command: String::from_utf8_lossy(&raw).into_owned(),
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
                    profile,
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
                configstrings.insert(idx as u16, val);
            }
            SvcOp::Baseline => {
                let newnum = reader.read_bits(GENTITYNUM_BITS)?;
                if newnum < 0 || (newnum as usize) >= MAX_GENTITIES {
                    return Err(NetError::Protocol(format!(
                        "baseline entity number out of range: {newnum}"
                    )));
                }
                let state = read_delta_entity(reader, &null_state, newnum, profile)?;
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

    let next_old_num = |idx: usize| -> i32 {
        old_slice
            .get(idx)
            .map_or(MAX_GENTITIES as i32, |e| e.number)
    };

    let mut old_num = next_old_num(old_index);
    let mut last_new_num = -1i32;

    loop {
        let new_num = reader.read_bits(GENTITYNUM_BITS)?;
        if new_num >= ENTITYNUM_NONE {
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
        if out.len() >= MAX_GENTITIES {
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

/// Write an `svc_snapshot` using a flat `MAX_GENTITIES`-indexed entity baseline slice.
pub(crate) fn write_snapshot_with_slice(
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
    let mut old_idx = 0usize;
    let mut new_idx = 0usize;

    while old_idx < old_ents.len() || new_idx < new_ents.len() {
        let old_num = old_ents
            .get(old_idx)
            .map_or(MAX_GENTITIES as i32, |e| e.number);
        let new_num = new_ents
            .get(new_idx)
            .map_or(MAX_GENTITIES as i32, |e| e.number);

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

    writer.write_bits(ENTITYNUM_NONE, GENTITYNUM_BITS)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity_stream(numbers: &[i32]) -> Vec<u8> {
        let mut w = MsgWriter::new(MAX_MSGLEN);
        let base = EntityState::default();
        for &number in numbers {
            let to = EntityState {
                number,
                ..EntityState::default()
            };
            write_delta_entity(&mut w, &base, Some(&to), true, ProtocolProfile::EtLegacy).unwrap();
        }
        w.write_bits(ENTITYNUM_NONE, GENTITYNUM_BITS).unwrap();
        w.write_long(0).unwrap(); // trailing data so the stream is not at EOF
        w.into_bytes()
    }

    fn parse(bytes: &[u8]) -> Result<Vec<EntityState>, NetError> {
        let mut r = MsgReader::new(bytes);
        parse_packet_entities(&mut r, None, &BTreeMap::new(), ProtocolProfile::EtLegacy)
    }

    #[test]
    fn packet_entities_accept_ascending_numbers() {
        let ents = parse(&entity_stream(&[0, 5, 1022])).unwrap();
        let nums: Vec<i32> = ents.iter().map(|e| e.number).collect();
        assert_eq!(nums, vec![0, 5, 1022]);
    }

    #[test]
    fn packet_entities_reject_duplicate_or_descending_numbers() {
        // Repeated `new_num = 0` records must be rejected so hostile packets cannot amplify memory.
        assert!(matches!(
            parse(&entity_stream(&[0, 0, 0, 0])),
            Err(NetError::Protocol(_))
        ));
        assert!(matches!(
            parse(&entity_stream(&[7, 3])),
            Err(NetError::Protocol(_))
        ));
    }

    #[test]
    fn history_survives_extreme_message_numbers() {
        // `latest + 1` / `new - old` must not overflow on crafted demos with extreme sequence numbers.
        let mut history = SnapshotHistory::new();
        for message_num in [i32::MAX, i32::MIN, -5, i32::MAX - 1, i32::MAX, 0] {
            history.record(Snapshot {
                message_num,
                valid: true,
                ..Snapshot::default()
            });
        }
        assert!(history.get(0).is_some());

        // `message_num - delta_byte` near `i32::MIN` saturates to an uncompressed snapshot.
        let profile = ProtocolProfile::EtLegacy;
        let old = Snapshot {
            message_num: 0,
            valid: true,
            ..Snapshot::default()
        };
        let snap = Snapshot {
            server_time: i32::MAX,
            message_num: 3,
            valid: true,
            ..Snapshot::default()
        };
        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.set_bitstream();
        write_snapshot(&mut w, &snap, Some(&old), &BTreeMap::new(), profile).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        let bytes = w.into_bytes();
        let mut r = MsgReader::new(&bytes);
        r.set_bitstream();
        assert_eq!(r.read_byte().unwrap(), SvcOp::Snapshot as u8);
        let parsed = SnapshotHistory::new()
            .parse_snapshot(&mut r, i32::MIN + 1, 0, profile)
            .unwrap();
        assert_eq!(parsed.delta_num, i32::MIN);
        assert!(parsed.valid);
    }

    // `svc_download`, gamestate bounds, PACKET_BACKUP ring, and entity merge.

    fn bitstream(write: impl FnOnce(&mut MsgWriter)) -> Vec<u8> {
        let mut w = MsgWriter::new(MAX_MSGLEN);
        write(&mut w);
        w.into_bytes()
    }

    fn download(bytes: &[u8]) -> Result<DownloadMessage, NetError> {
        parse_download(&mut MsgReader::new(bytes))
    }

    #[test]
    fn download_www_redirect_error_and_blocks_decode() {
        // `DLTYPE_WWW` (-1): url, size, flags (`SV_SetupDownloadFile` / `SV_CheckFallbackURL`).
        let www = bitstream(|w| {
            w.write_short(DLTYPE_WWW).unwrap();
            w.write_string("http://dl.invalid/x.pk3").unwrap();
            w.write_long(123_456).unwrap();
            w.write_long(DL_FLAG_URL).unwrap();
        });
        let expected = DownloadMessage::WwwRedirect {
            url: "http://dl.invalid/x.pk3".to_owned(),
            size: 123_456,
            flags: DL_FLAG_URL,
        };
        assert_eq!(download(&www).unwrap(), expected);

        // `SV_BadDownload`: block 0 with a negative size, followed by the reason.
        let err = bitstream(|w| {
            w.write_short(0).unwrap();
            w.write_long(-1).unwrap();
            w.write_string("File \"x.pk3\" not found on server")
                .unwrap();
        });
        let expected = DownloadMessage::Error("File \"x.pk3\" not found on server".to_owned());
        assert_eq!(download(&err).unwrap(), expected);

        // Block 0 carries the size, later blocks do not; an empty block is EOF.
        let first = bitstream(|w| {
            w.write_short(0).unwrap();
            w.write_long(4).unwrap();
            w.write_short(2).unwrap();
            w.write_data(b"PK").unwrap();
        });
        let expected = DownloadBlock {
            block: 0,
            total_size: Some(4),
            data: b"PK".to_vec(),
        };
        assert_eq!(download(&first).unwrap(), DownloadMessage::Block(expected));
        let last = bitstream(|w| {
            w.write_short(7).unwrap();
            w.write_short(0).unwrap();
        });
        let expected = DownloadBlock {
            block: 7,
            total_size: None,
            data: Vec::new(),
        };
        assert_eq!(download(&last).unwrap(), DownloadMessage::Block(expected));
    }

    #[test]
    fn download_block_indices_past_i16_max_are_unsigned() {
        for block in [32_767u16, 32_768, 40_000, 65_534] {
            let bytes = bitstream(|w| {
                w.write_short(block as i16).unwrap();
                w.write_short(2).unwrap();
                w.write_data(b"ab").unwrap();
            });
            let expected = DownloadBlock {
                block,
                total_size: None,
                data: b"ab".to_vec(),
            };
            assert_eq!(
                download(&bytes).unwrap(),
                DownloadMessage::Block(expected),
                "{block}"
            );
        }
    }

    #[test]
    fn malformed_downloads_are_rejected() {
        // Negative chunk length.
        let bad_len = bitstream(|w| {
            w.write_short(3).unwrap();
            w.write_short(-5).unwrap();
        });
        assert!(matches!(download(&bad_len), Err(NetError::Protocol(_))));

        // Chunk length larger than the remaining message.
        let truncated = bitstream(|w| {
            w.write_short(3).unwrap();
            w.write_short(1000).unwrap();
            w.write_data(b"abc").unwrap();
        });
        assert!(download(&truncated).is_err());
    }

    fn gamestate_body(write: impl FnOnce(&mut MsgWriter)) -> Result<Gamestate, NetError> {
        let bytes = bitstream(|w| {
            w.write_long(9).unwrap(); // serverCommandSequence
            write(w);
        });
        parse_gamestate(&mut MsgReader::new(&bytes), ProtocolProfile::EtLegacy)
    }

    #[test]
    fn gamestate_rejects_bad_sub_opcodes_indices_and_truncation() {
        let ok = gamestate_body(|w| {
            w.write_byte(SvcOp::Configstring as u8).unwrap();
            w.write_short(0).unwrap();
            w.write_big_string(r"\mapname\old").unwrap();
            // A repeated index replaces the earlier string, like `CL_ParseGamestate`.
            w.write_byte(SvcOp::Configstring as u8).unwrap();
            w.write_short(0).unwrap();
            w.write_big_string(r"\mapname\oasis").unwrap();
            w.write_byte(SvcOp::Configstring as u8).unwrap();
            w.write_short((MAX_CONFIGSTRINGS - 1) as i16).unwrap();
            w.write_big_string("last").unwrap();
            w.write_byte(SvcOp::Eof as u8).unwrap();
            w.write_long(5).unwrap();
            w.write_long(-77).unwrap();
        })
        .unwrap();
        assert_eq!(ok.server_command_sequence, 9);
        assert_eq!(ok.configstrings.len(), 2);
        assert_eq!(ok.server_info().get("mapname"), Some("oasis"));
        let last = ok.configstrings.get(&1023).map(String::as_str);
        assert_eq!(last, Some("last"));
        assert_eq!((ok.client_num, ok.checksum_feed), (5, -77));

        for idx in [-1i16, MAX_CONFIGSTRINGS as i16, i16::MAX] {
            let res = gamestate_body(|w| {
                w.write_byte(SvcOp::Configstring as u8).unwrap();
                w.write_short(idx).unwrap();
                w.write_big_string("x").unwrap();
                w.write_byte(SvcOp::Eof as u8).unwrap();
            });
            assert!(matches!(res, Err(NetError::Protocol(_))), "index {idx}");
        }

        for op in [
            SvcOp::Bad as u8,
            SvcOp::Gamestate as u8,
            SvcOp::ServerCommand as u8,
            SvcOp::Snapshot as u8,
            42,
        ] {
            let res = gamestate_body(|w| w.write_byte(op).unwrap());
            assert!(matches!(res, Err(NetError::Protocol(_))), "sub-opcode {op}");
        }

        // No svc_EOF / clientNum / checksumFeed: the reader runs off the end.
        let truncated = gamestate_body(|w| {
            w.write_byte(SvcOp::Configstring as u8).unwrap();
            w.write_short(1).unwrap();
            w.write_big_string("x").unwrap();
        });
        assert!(truncated.is_err());
    }

    fn snapshot_header(write: impl FnOnce(&mut MsgWriter)) -> Vec<u8> {
        bitstream(|w| {
            w.write_long(1000).unwrap(); // serverTime
            w.write_byte(0).unwrap(); // deltaNum: uncompressed
            w.write_byte(0).unwrap(); // snapFlags
            write(w);
        })
    }

    #[test]
    fn snapshot_area_mask_is_bounded_by_max_map_area_bytes() {
        let profile = ProtocolProfile::EtLegacy;
        let too_long = snapshot_header(|w| {
            w.write_byte((MAX_MAP_AREA_BYTES + 1) as u8).unwrap();
            w.write_data(&[0xFF; MAX_MAP_AREA_BYTES + 1]).unwrap();
        });
        let mut r = MsgReader::new(&too_long);
        let res = SnapshotHistory::new().parse_snapshot(&mut r, 1, 0, profile);
        assert!(matches!(res, Err(NetError::Protocol(_))));

        let snap = Snapshot {
            server_time: 1000,
            message_num: 1,
            area_mask: vec![0xA5; MAX_MAP_AREA_BYTES],
            valid: true,
            ..Snapshot::default()
        };
        let max_len = bitstream(|w| {
            write_snapshot(w, &snap, None, &BTreeMap::new(), profile).unwrap();
        });
        let mut r = MsgReader::new(&max_len);
        assert_eq!(r.read_byte().unwrap(), SvcOp::Snapshot as u8);
        let mut history = SnapshotHistory::new();
        let parsed = history.parse_snapshot(&mut r, 1, 0, profile).unwrap();
        assert_eq!(parsed.area_mask, snap.area_mask);
    }

    fn valid_snap(message_num: i32) -> Snapshot {
        Snapshot {
            message_num,
            server_time: message_num * 50,
            valid: true,
            ..Snapshot::default()
        }
    }

    #[test]
    fn packet_backup_ring_wraps_and_invalidates_skipped_slots() {
        let mut history = SnapshotHistory::new();
        for n in 1..=40 {
            history.record(valid_snap(n));
        }
        assert_eq!(history.latest().map(|s| s.message_num), Some(40));
        // Slot 40 & PACKET_MASK == 8 now holds 40: message 8 is gone, 9..=40 remain.
        assert!(history.get(8).is_none());
        assert!((9..=40).all(|n| history.get(n).is_some()));
        assert!(history.get(41).is_none());
        assert!(history.get(-1).is_none());

        // Dropping message 41 invalidates the slot it would have reused (message 9), so a
        // wrapped-around delta can never reference stale data (`CL_ParseSnapshot`).
        history.record(valid_snap(42));
        assert!(history.get(9).is_none(), "skipped slot must be invalidated");
        assert!(history.get(10).is_none(), "overwritten by 42");
        assert!(history.get(11).is_some());

        // A gap of more than PACKET_BACKUP invalidates every older slot.
        history.record(valid_snap(42 + 3 * PACKET_BACKUP as i32));
        let latest = 42 + 3 * PACKET_BACKUP as i32;
        assert_eq!(history.latest().map(|s| s.message_num), Some(latest));
        assert!((1..latest).all(|n| history.get(n).is_none()));

        // Invalid snapshots are never recorded.
        history.record(Snapshot {
            valid: false,
            ..valid_snap(latest + 1)
        });
        assert_eq!(history.latest().map(|s| s.message_num), Some(latest));
    }

    #[test]
    fn delta_from_a_snapshot_outside_the_ring_is_invalid() {
        let profile = ProtocolProfile::EtLegacy;
        let mut history = SnapshotHistory::new();
        for n in 1..=40 {
            history.record(valid_snap(n));
        }
        // Message 45 deltas from 5 (delta byte 40): older than PACKET_BACKUP, so gone.
        let old = valid_snap(5);
        let new = valid_snap(45);
        let bytes = bitstream(|w| {
            write_snapshot(w, &new, Some(&old), &BTreeMap::new(), profile).unwrap();
        });
        let mut r = MsgReader::new(&bytes);
        assert_eq!(r.read_byte().unwrap(), SvcOp::Snapshot as u8);
        let parsed = history.parse_snapshot(&mut r, 45, 0, profile).unwrap();
        assert_eq!(parsed.delta_num, 5);
        assert!(!parsed.valid);
        assert_eq!(history.latest().map(|s| s.message_num), Some(40));
        assert!(history.get(45).is_none());

        // The same delta from a snapshot still in the ring (message 20) is valid.
        let old = valid_snap(20);
        let bytes = bitstream(|w| {
            write_snapshot(w, &new, Some(&old), &BTreeMap::new(), profile).unwrap();
        });
        let mut r = MsgReader::new(&bytes);
        r.read_byte().unwrap();
        let parsed = history.parse_snapshot(&mut r, 45, 0, profile).unwrap();
        assert_eq!(parsed.delta_num, 20);
        assert!(parsed.valid);
        assert_eq!(history.latest().map(|s| s.message_num), Some(45));
    }

    fn numbered(number: i32, e_type: i32) -> EntityState {
        EntityState {
            number,
            e_type,
            ..EntityState::default()
        }
    }

    #[test]
    fn packet_entities_merge_keeps_updates_removes_and_adds_from_baselines() {
        let profile = ProtocolProfile::EtLegacy;
        let old = [numbered(3, 1), numbered(5, 1), numbered(9, 1)];
        let mut baselines = BTreeMap::new();
        baselines.insert(7, numbered(7, 4));
        let bytes = bitstream(|w| {
            // 3: absent from the stream -> kept as is.
            write_delta_entity(w, &old[1], Some(&numbered(5, 2)), false, profile).unwrap();
            // 7: new, unchanged from its baseline (forced "no delta" record).
            write_delta_entity(w, &baselines[&7], Some(&numbered(7, 4)), true, profile).unwrap();
            // 9: removed.
            write_delta_entity(w, &old[2], None, true, profile).unwrap();
            w.write_bits(ENTITYNUM_NONE, GENTITYNUM_BITS).unwrap();
            w.write_long(0).unwrap();
        });
        let mut r = MsgReader::new(&bytes);
        let merged = parse_packet_entities(&mut r, Some(&old[..]), &baselines, profile).unwrap();
        assert_eq!(merged, vec![numbered(3, 1), numbered(5, 2), numbered(7, 4)]);
    }

    #[test]
    fn packet_entities_reject_truncation_and_bad_field_counts() {
        let profile = ProtocolProfile::EtLegacy;
        // No ENTITYNUM_NONE terminator.
        let (null, four) = (EntityState::default(), numbered(4, 1));
        let mut w = MsgWriter::new(64);
        write_delta_entity(&mut w, &null, Some(&four), true, profile).unwrap();
        let bytes = w.into_bytes();
        let mut r = MsgReader::new(&bytes);
        let res = parse_packet_entities(&mut r, None, &BTreeMap::new(), profile);
        assert!(res.is_err());

        // A delta record claiming more fields than `entityState_t` has (`lc > numFields`).
        let bytes = bitstream(|w| {
            w.write_bits(4, GENTITYNUM_BITS).unwrap();
            w.write_bits(0, 1).unwrap(); // not removed
            w.write_bits(1, 1).unwrap(); // delta
            w.write_byte(200).unwrap(); // field count
            w.write_long(0).unwrap();
        });
        let mut r = MsgReader::new(&bytes);
        let res = parse_packet_entities(&mut r, None, &BTreeMap::new(), profile);
        assert!(matches!(res, Err(NetError::Protocol(_))));
    }

    fn server_message_with(
        profile: ProtocolProfile,
        cmd_seq: &mut i32,
        history: &mut SnapshotHistory,
        write: impl FnOnce(&mut MsgWriter),
    ) -> Result<ServerMessage, NetError> {
        let bytes = bitstream(|w| {
            w.write_long(0).unwrap(); // reliable acknowledge
            write(w);
        });
        let mut r = MsgReader::new(&bytes);
        parse_server_message(&mut r, 1, cmd_seq, history, profile)
    }

    fn server_message(
        profile: ProtocolProfile,
        write: impl FnOnce(&mut MsgWriter),
    ) -> Result<ServerMessage, NetError> {
        server_message_with(profile, &mut 0, &mut SnapshotHistory::new(), write)
    }

    fn commands_of(events: &[ServerEvent]) -> Vec<(i32, &str)> {
        events
            .iter()
            .filter_map(|ev| match ev {
                ServerEvent::ServerCommand {
                    sequence, command, ..
                } => Some((*sequence, &**command)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn server_message_rejects_unknown_and_gamestate_only_opcodes() {
        let legacy = ProtocolProfile::EtLegacy;
        // svc_bad, svc_configstring and svc_baseline (gamestate-only), then unknown opcodes.
        for op in [0u8, 3, 4, 11, 255] {
            let res = server_message(legacy, |w| w.write_byte(op).unwrap());
            assert!(matches!(res, Err(NetError::Protocol(_))), "opcode {op}");
        }

        // A message that just stops (no svc_EOF) is an error; svc_nop alone is skipped.
        let res = server_message(legacy, |w| w.write_byte(SvcOp::Nop as u8).unwrap());
        assert!(matches!(res, Err(NetError::UnexpectedEof(_))));
        let res = server_message(legacy, |w| {
            w.write_byte(SvcOp::Nop as u8).unwrap();
            w.write_byte(SvcOp::Eof as u8).unwrap();
        });
        assert!(res.unwrap().events.is_empty());
    }

    #[test]
    fn server_commands_are_deduplicated_and_strip_high_ascii_on_260b() {
        let commands = |w: &mut MsgWriter| {
            for (seq, cmd) in [(4, "a"), (5, "say caf\u{e9}"), (5, "b"), (6, "100%")] {
                w.write_byte(SvcOp::ServerCommand as u8).unwrap();
                w.write_long(seq).unwrap();
                w.write_string(cmd).unwrap();
            }
            w.write_byte(SvcOp::Eof as u8).unwrap();
        };
        for (profile, say) in [
            (ProtocolProfile::EtLegacy, "say caf\u{e9}"),
            (ProtocolProfile::Et260b, "say caf.."),
        ] {
            let mut cmd_seq = 4;
            let mut history = SnapshotHistory::new();
            let msg = server_message_with(profile, &mut cmd_seq, &mut history, commands).unwrap();
            // Sequence 4 is already executed and the second 5 is a duplicate.
            assert_eq!(msg.events.len(), 2, "{profile:?}");
            assert_eq!(commands_of(&msg.events), vec![(5, say), (6, "100.")]);
            assert_eq!(cmd_seq, 6);
        }
    }

    #[test]
    fn server_command_keeps_raw_bytes_of_invalid_utf8() {
        // A 2.60b player named `J\xf6rg` on an ET:Legacy server, which does not strip
        // high-ASCII for a compatible client.
        let raw: &[u8] = b"cs 689 \"n\\J\xf6rg\"";
        let msg = server_message(ProtocolProfile::EtLegacy, |w| {
            w.write_byte(SvcOp::ServerCommand as u8).unwrap();
            w.write_long(1).unwrap();
            w.write_data(raw).unwrap();
            w.write_byte(0).unwrap();
            w.write_byte(SvcOp::Eof as u8).unwrap();
        })
        .unwrap();
        assert_eq!(msg.events.len(), 1, "{:?}", msg.events);
        let ServerEvent::ServerCommand {
            command, raw: got, ..
        } = &msg.events[0]
        else {
            panic!("expected a server command, got {:?}", msg.events);
        };
        assert_eq!(got.as_slice(), raw);
        assert_eq!(command, "cs 689 \"n\\J\u{fffd}rg\"");
    }

    #[test]
    fn gamestate_message_resets_snapshot_history() {
        let legacy = ProtocolProfile::EtLegacy;
        let mut history = SnapshotHistory::new();
        history.record(valid_snap(3));
        let mut cmd_seq = 0;
        let gs = Gamestate {
            server_command_sequence: 17,
            ..Gamestate::default()
        };
        let msg = server_message_with(legacy, &mut cmd_seq, &mut history, |w| {
            write_gamestate(w, &gs, legacy).unwrap();
            w.write_byte(SvcOp::Eof as u8).unwrap();
        })
        .unwrap();
        assert_eq!(msg.events, vec![ServerEvent::Gamestate(gs)]);
        assert_eq!(cmd_seq, 17);
        assert!(history.get(3).is_none());
        assert!(history.latest().is_none());
    }

    #[test]
    fn server_message_rejects_duplicate_snapshots_and_caps_events() {
        let legacy = ProtocolProfile::EtLegacy;
        let base_entities: Vec<EntityState> = (0..64).map(|i| numbered(i, 1)).collect();
        let base = Snapshot {
            message_num: 1,
            server_time: 100,
            entities: base_entities.clone(),
            valid: true,
            ..Snapshot::default()
        };
        let delta = Snapshot {
            message_num: 2,
            server_time: 150,
            entities: base_entities,
            valid: true,
            ..Snapshot::default()
        };

        // A normal packet with a reliable command followed by a single delta snapshot succeeds.
        let mut history = SnapshotHistory::new();
        history.record(base.clone());
        let mut cmd_seq = 0;
        let ok_bytes = bitstream(|w| {
            w.write_long(0).unwrap();
            w.write_byte(SvcOp::ServerCommand as u8).unwrap();
            w.write_long(1).unwrap();
            w.write_string("print \"ok\"").unwrap();
            write_snapshot(w, &delta, Some(&base), &BTreeMap::new(), legacy).unwrap();
            w.write_byte(SvcOp::Eof as u8).unwrap();
        });
        let ok = parse_server_message(
            &mut MsgReader::new(&ok_bytes),
            2,
            &mut cmd_seq,
            &mut history,
            legacy,
        )
        .unwrap();
        assert_eq!(ok.events.len(), 2);

        // Many delta snapshots packed into one server message are rejected on the second snapshot.
        let mut history = SnapshotHistory::new();
        history.record(base.clone());
        let mut cmd_seq = 0;
        let amp_bytes = bitstream(|w| {
            w.write_long(0).unwrap();
            for _ in 0..16 {
                write_snapshot(w, &delta, Some(&base), &BTreeMap::new(), legacy).unwrap();
            }
            w.write_byte(SvcOp::Eof as u8).unwrap();
        });
        let res = parse_server_message(
            &mut MsgReader::new(&amp_bytes),
            2,
            &mut cmd_seq,
            &mut history,
            legacy,
        );
        assert!(matches!(res, Err(NetError::Protocol(_))));
    }
}
