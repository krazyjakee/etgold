use std::collections::BTreeMap;

use super::gamestate::{DownloadBlock, Gamestate};
use super::history::Snapshot;
use crate::error::NetError;
use crate::msg::MsgWriter;
use crate::protocol::{
    ENTITY_RAW_FIELDS, EntityState, ProtocolProfile, SvcOp, ZERO_ENTITY_RAW_FIELDS,
    write_delta_entity, write_delta_entity_raw, write_delta_playerstate,
};

/// Write a complete `svc_gamestate` message (including the leading `SvcOp::Gamestate` opcode).
pub fn write_gamestate(
    writer: &mut MsgWriter,
    gs: &Gamestate,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    writer.write_byte(SvcOp::Gamestate as u8)?;
    writer.write_long(gs.server_command_sequence)?;

    for (&idx, val) in &gs.configstrings {
        writer.write_byte(SvcOp::Configstring as u8)?;
        writer.write_short(idx as i16)?;
        writer.write_big_string(val)?;
    }

    for (&num, ent) in &gs.baselines {
        writer.write_byte(SvcOp::Baseline as u8)?;
        let ent_raw = ent.raw_fields();
        write_delta_entity_raw(
            writer,
            &ZERO_ENTITY_RAW_FIELDS,
            &ent_raw,
            i32::from(num),
            true,
            profile,
        )?;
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
            if let Some(base) = baseline_for(new_num) {
                if base.e_type == 0 && *base == default_baseline {
                    let new_raw = new_ents[new_idx].raw_fields();
                    write_delta_entity_raw(
                        writer,
                        &ZERO_ENTITY_RAW_FIELDS,
                        &new_raw,
                        new_num,
                        true,
                        profile,
                    )?;
                } else {
                    write_delta_entity(writer, base, Some(&new_ents[new_idx]), true, profile)?;
                }
            } else {
                let new_raw = new_ents[new_idx].raw_fields();
                write_delta_entity_raw(
                    writer,
                    &ZERO_ENTITY_RAW_FIELDS,
                    &new_raw,
                    new_num,
                    true,
                    profile,
                )?;
            }
            new_idx += 1;
        } else {
            write_delta_entity(writer, &old_ents[old_idx], None, true, profile)?;
            old_idx += 1;
        }
    }

    writer.write_bits(entitynum_none, entity_num_bits)?;
    Ok(())
}

/// Write an `svc_snapshot` using pre-marshaled `[u32; ENTITY_RAW_FIELDS]` tables for `snap`,
/// `old_snap`, and `baselines`, calling [`write_delta_entity_raw`] directly to avoid re-marshaling
/// 71-field `EntityState` structs per client.
///
/// Bit-for-bit identical to [`write_snapshot`] / [`write_snapshot_with_slice`].
pub fn write_snapshot_with_raw(
    writer: &mut MsgWriter,
    snap: &Snapshot,
    snap_entities_raw: &[[u32; ENTITY_RAW_FIELDS]],
    old_snap: Option<(&Snapshot, &[[u32; ENTITY_RAW_FIELDS]])>,
    baselines_raw: &[[u32; ENTITY_RAW_FIELDS]],
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    if snap.entities.len() != snap_entities_raw.len() {
        return Err(NetError::Protocol(format!(
            "write_snapshot_with_raw: snap raw slice len {} != entities len {}",
            snap_entities_raw.len(),
            snap.entities.len()
        )));
    }
    if let Some((old, old_raw)) = old_snap
        && old.entities.len() != old_raw.len()
    {
        return Err(NetError::Protocol(format!(
            "write_snapshot_with_raw: old raw slice len {} != entities len {}",
            old_raw.len(),
            old.entities.len()
        )));
    }

    writer.write_byte(SvcOp::Snapshot as u8)?;
    writer.write_long(snap.server_time)?;

    let delta_byte: u8 = match old_snap {
        Some((old, _)) if snap.message_num > old.message_num => {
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
        old_snap.map(|(o, _)| &o.player_state),
        &snap.player_state,
        profile,
    )?;

    let (old_ents, old_raw) = old_snap.map_or((&[][..], &[][..]), |(o, r)| {
        (o.entities.as_slice(), r)
    });
    let new_ents = snap.entities.as_slice();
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
            write_delta_entity_raw(
                writer,
                &old_raw[old_idx],
                &snap_entities_raw[new_idx],
                new_num,
                false,
                profile,
            )?;
            old_idx += 1;
            new_idx += 1;
        } else if new_num < old_num {
            let base_raw = baselines_raw
                .get(new_num as usize)
                .unwrap_or(&ZERO_ENTITY_RAW_FIELDS);
            write_delta_entity_raw(
                writer,
                base_raw,
                &snap_entities_raw[new_idx],
                new_num,
                true,
                profile,
            )?;
            new_idx += 1;
        } else {
            writer.write_bits_bitstream(old_num, entity_num_bits)?;
            writer.write_bit(true)?; // remove
            old_idx += 1;
        }
    }

    writer.write_bits_bitstream(entitynum_none, entity_num_bits)?;
    Ok(())
}
