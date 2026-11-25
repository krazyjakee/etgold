//! Protocol 84 server message parser (`svc_gamestate`, `svc_snapshot`, `svc_serverCommand`,
//! `svc_download`) and 32-entry delta snapshot history ring (`client/cl_parse.c`).

use std::collections::BTreeMap;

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

    /// Apply this gamestate's `sv_pure` manifest and `checksum_feed` directly to a [`Vfs`].
    pub fn apply_to_vfs(&self, vfs: &mut Vfs) {
        let sys = self.system_info();
        let is_pure = sys
            .get("sv_pure")
            .and_then(|s| s.parse::<i32>().ok())
            .is_some_and(|v| v != 0);
        if is_pure {
            let paks: Vec<i32> = sys
                .get("sv_paks")
                .map(|s| {
                    s.split_whitespace()
                        .filter_map(|tok| tok.parse::<i32>().ok())
                        .collect()
                })
                .unwrap_or_default();
            if !paks.is_empty() {
                let names: Vec<String> = sys
                    .get("sv_pakNames")
                    .map(|s| s.split_whitespace().map(ToOwned::to_owned).collect())
                    .unwrap_or_default();
                vfs.set_pure_server(self.checksum_feed as u32, &paks, &names);
                return;
            }
        }
        vfs.clear_pure_server();
    }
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
    /// Legacy UDP block transfer (`block >= 0`).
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

/// 32-entry circular snapshot history buffer (`PACKET_BACKUP = 32`) + entity baselines.
#[derive(Debug, Clone)]
pub struct SnapshotHistory {
    snapshots: Vec<Option<Snapshot>>,
    baselines: BTreeMap<u16, EntityState>,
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
            snapshots: vec![None; PACKET_BACKUP],
            baselines: BTreeMap::new(),
            latest_message_num: 0,
        }
    }

    /// Clear all stored snapshots and entity baselines.
    pub fn clear(&mut self) {
        self.snapshots.fill(None);
        self.baselines.clear();
        self.latest_message_num = 0;
    }

    /// Replace entity baselines (typically called when a new [`Gamestate`] arrives).
    pub fn set_baselines(&mut self, baselines: BTreeMap<u16, EntityState>) {
        self.baselines = baselines;
    }

    /// Borrow the current entity baselines map.
    #[must_use]
    pub fn baselines(&self) -> &BTreeMap<u16, EntityState> {
        &self.baselines
    }

    /// Look up a valid cached snapshot by its exact `message_num`.
    #[must_use]
    pub fn get(&self, message_num: i32) -> Option<&Snapshot> {
        if message_num < 0 {
            return None;
        }
        let slot = self.snapshots[(message_num as usize) & PACKET_MASK].as_ref()?;
        if slot.valid && slot.message_num == message_num {
            Some(slot)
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
        // `i64` so untrusted message numbers near `i32::MIN` / `i32::MAX` cannot overflow.
        let new_msg = i64::from(snap.message_num);
        let mut old_msg = i64::from(self.latest_message_num) + 1;
        if new_msg - old_msg >= PACKET_BACKUP as i64 {
            old_msg = new_msg - (PACKET_BACKUP as i64 - 1);
        }
        while old_msg < new_msg {
            if old_msg >= 0 {
                let idx = (old_msg as usize) & PACKET_MASK;
                if let Some(existing) = &mut self.snapshots[idx] {
                    existing.valid = false;
                }
            }
            old_msg += 1;
        }
        let msg_num = snap.message_num;
        self.snapshots[(msg_num as usize) & PACKET_MASK] = Some(snap);
        self.latest_message_num = msg_num;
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

            let entities = parse_packet_entities(
                reader,
                old_snap.map(|s| s.entities.as_slice()),
                &self.baselines,
                profile,
            )?;

            (valid, area_mask, player_state, entities)
        };

        let snap = Snapshot {
            server_time,
            message_num,
            delta_num,
            snap_flags,
            area_mask,
            player_state,
            entities,
            server_command_num,
            valid,
        };

        if snap.valid {
            self.record(snap.clone());
        }

        Ok(snap)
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
        /// Command text (e.g. `cs ...`, `print ...`, `disconnect ...`).
        command: String,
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

/// Parse a full descrambled server message payload (`CL_ParseServerMessage`).
pub fn parse_server_message(
    reader: &mut MsgReader<'_>,
    message_num: i32,
    server_command_sequence: &mut i32,
    history: &mut SnapshotHistory,
    profile: ProtocolProfile,
) -> Result<ServerMessage, NetError> {
    reader.set_bitstream();
    reader.set_strip_high_ascii(profile.strip_high_ascii());

    let reliable_acknowledge = reader.read_long()?;
    let mut events = Vec::new();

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
                let gs = parse_gamestate(reader, profile)?;
                *server_command_sequence = gs.server_command_sequence;
                history.clear();
                history.set_baselines(gs.baselines.clone());
                events.push(ServerEvent::Gamestate(gs));
            }
            SvcOp::ServerCommand => {
                let seq = reader.read_long()?;
                let cmd = reader.read_string()?;
                if seq > *server_command_sequence {
                    *server_command_sequence = seq;
                    events.push(ServerEvent::ServerCommand {
                        sequence: seq,
                        command: cmd,
                    });
                }
            }
            SvcOp::Download => {
                let dl = parse_download(reader)?;
                events.push(ServerEvent::Download(dl));
            }
            SvcOp::Snapshot => {
                let snap = history.parse_snapshot(
                    reader,
                    message_num,
                    *server_command_sequence,
                    profile,
                )?;
                events.push(ServerEvent::Snapshot(snap));
            }
            SvcOp::Bad | SvcOp::Configstring | SvcOp::Baseline => {
                return Err(NetError::Protocol(format!(
                    "unexpected top-level server opcode {op:?}"
                )));
            }
        }
    }

    Ok(ServerMessage {
        reliable_acknowledge,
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

    if block_raw < 0 {
        return Err(NetError::Protocol(format!(
            "invalid svc_download block index {block_raw}"
        )));
    }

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
            let base = baselines
                .get(&(new_num as u16))
                .unwrap_or(&default_baseline);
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
            let base = baselines
                .get(&(new_num as u16))
                .unwrap_or(&default_baseline);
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
            write_delta_entity(&mut w, &base, Some(&to), true, ProtocolProfile::EtLegacy)
                .unwrap();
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
        // Regression for #179: repeated `new_num = 0` records amplified memory.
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
        // Regression for #178: `latest + 1` / `new - old` overflowed on crafted demos.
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
}
