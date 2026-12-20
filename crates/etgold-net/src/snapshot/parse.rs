use std::collections::BTreeMap;
use std::sync::Arc;

use etgold_cvar::InfoString;

use super::gamestate::{
    DLTYPE_WWW, DownloadBlock, DownloadMessage, Gamestate, ServerEvent, ServerMessage,
    SharedServerEvent, SharedServerMessage, resolve_systeminfo_profile,
};
use super::history::SnapshotHistory;
use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader};
use crate::protocol::{
    EntityState, MAX_CONFIGSTRINGS, ProtocolProfile, SvcOp, read_delta_entity,
    read_delta_entity_after_remove_bit,
};
use crate::systeminfo::CS_SYSTEMINFO;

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
    let mut out = Vec::new();
    parse_packet_entities_with_into(
        reader,
        old_entities,
        |num| baselines.get(&(num as u16)),
        profile,
        &mut out,
    )?;
    Ok(out)
}

/// Parse the delta-encoded entity list of an `svc_snapshot` directly into `out`, reusing its
/// allocation (`CL_ParsePacketEntities`).
pub fn parse_packet_entities_into(
    reader: &mut MsgReader<'_>,
    old_entities: Option<&[EntityState]>,
    baselines: &BTreeMap<u16, EntityState>,
    profile: ProtocolProfile,
    out: &mut Vec<EntityState>,
) -> Result<(), NetError> {
    parse_packet_entities_with_into(
        reader,
        old_entities,
        |num| baselines.get(&(num as u16)),
        profile,
        out,
    )
}

pub(super) fn parse_packet_entities_with_into<'a>(
    reader: &mut MsgReader<'_>,
    old_entities: Option<&[EntityState]>,
    baseline_for: impl Fn(i32) -> Option<&'a EntityState>,
    profile: ProtocolProfile,
    out: &mut Vec<EntityState>,
) -> Result<(), NetError> {
    let old_slice = old_entities.unwrap_or(&[]);
    let mut old_index = 0usize;
    out.clear();
    if out.capacity() < old_slice.len() {
        out.reserve(old_slice.len() - out.capacity());
    }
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
        let new_num = reader.read_bits_bitstream(entity_num_bits)?;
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

        let copy_start = old_index;
        while old_num < new_num {
            old_index += 1;
            old_num = next_old_num(old_index);
        }
        if old_index > copy_start {
            out.extend_from_slice(&old_slice[copy_start..old_index]);
        }

        if old_num == new_num {
            if !reader.read_bit()? {
                out.push(old_slice[old_index]);
                let slot = out.last_mut().expect("just pushed");
                slot.number = new_num;
                read_delta_entity_after_remove_bit(reader, slot, profile)?;
            }
            old_index += 1;
            old_num = next_old_num(old_index);
        } else {
            let base = baseline_for(new_num).unwrap_or(&default_baseline);
            if !reader.read_bit()? {
                out.push(*base);
                let slot = out.last_mut().expect("just pushed");
                slot.number = new_num;
                read_delta_entity_after_remove_bit(reader, slot, profile)?;
            }
        }
    }

    if old_index < old_slice.len() {
        out.extend_from_slice(&old_slice[old_index..]);
    }

    Ok(())
}
