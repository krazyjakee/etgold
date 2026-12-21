//! Delta compression of `usercmd_t`, `entityState_t` and `playerState_t` (`qcommon/msg.c`).

use crate::error::NetError;
use crate::huffman::{StaticHuffCodec, msg_huffman_codec};
use crate::msg::{MsgReader, MsgWriter};

use super::{
    ENTITY_RAW_FIELDS, EntityState, FLOAT_INT_BIAS, FLOAT_INT_BITS, PlayerState, ProtocolProfile,
    UserCmd,
};

/// Write a keyed delta `usercmd_t` (`MSG_WriteDeltaUsercmdKey`).
pub fn write_delta_usercmd_key(
    writer: &mut MsgWriter,
    mut key: i32,
    from: &UserCmd,
    to: &UserCmd,
) -> Result<(), NetError> {
    let time_delta = to.server_time.wrapping_sub(from.server_time);
    if (0..256).contains(&time_delta) {
        writer.write_bit(true)?;
        writer.write_bits(time_delta, 8)?;
    } else {
        writer.write_bit(false)?;
        writer.write_bits(to.server_time, 32)?;
    }

    if from.angles == to.angles
        && from.forward_move == to.forward_move
        && from.right_move == to.right_move
        && from.up_move == to.up_move
        && from.buttons == to.buttons
        && from.wbuttons == to.wbuttons
        && from.weapon == to.weapon
        && from.flags == to.flags
        && from.double_tap == to.double_tap
        && from.ident_client == to.ident_client
    {
        writer.write_bit(false)?;
        return Ok(());
    }

    key ^= to.server_time;
    writer.write_bit(true)?;
    writer.write_delta_key(key, from.angles[0], to.angles[0], 16)?;
    writer.write_delta_key(key, from.angles[1], to.angles[1], 16)?;
    writer.write_delta_key(key, from.angles[2], to.angles[2], 16)?;
    writer.write_delta_key(
        key,
        i32::from(from.forward_move),
        i32::from(to.forward_move),
        8,
    )?;
    writer.write_delta_key(key, i32::from(from.right_move), i32::from(to.right_move), 8)?;
    writer.write_delta_key(key, i32::from(from.up_move), i32::from(to.up_move), 8)?;
    writer.write_delta_key(key, i32::from(from.buttons), i32::from(to.buttons), 8)?;
    writer.write_delta_key(key, i32::from(from.wbuttons), i32::from(to.wbuttons), 8)?;
    writer.write_delta_key(key, i32::from(from.weapon), i32::from(to.weapon), 8)?;
    writer.write_delta_key(key, i32::from(from.flags), i32::from(to.flags), 8)?;
    writer.write_delta_key(key, i32::from(from.double_tap), i32::from(to.double_tap), 3)?;
    writer.write_delta_key(
        key,
        i32::from(from.ident_client),
        i32::from(to.ident_client),
        8,
    )?;
    Ok(())
}

/// Read a keyed delta `usercmd_t` (`MSG_ReadDeltaUsercmdKey`).
pub fn read_delta_usercmd_key(
    reader: &mut MsgReader<'_>,
    mut key: i32,
    from: &UserCmd,
) -> Result<UserCmd, NetError> {
    let mut to = *from;
    if reader.read_bit()? {
        to.server_time = from.server_time.wrapping_add(reader.read_bits(8)?);
    } else {
        to.server_time = reader.read_bits(32)?;
    }

    if reader.read_bit()? {
        key ^= to.server_time;
        to.angles[0] = reader.read_delta_key(key, from.angles[0], 16)?;
        to.angles[1] = reader.read_delta_key(key, from.angles[1], 16)?;
        to.angles[2] = reader.read_delta_key(key, from.angles[2], 16)?;

        let mut fwd = reader.read_delta_key(key, i32::from(from.forward_move), 8)? as i8;
        if fwd == -128 {
            fwd = -127;
        }
        to.forward_move = fwd;

        let mut right = reader.read_delta_key(key, i32::from(from.right_move), 8)? as i8;
        if right == -128 {
            right = -127;
        }
        to.right_move = right;

        let mut up = reader.read_delta_key(key, i32::from(from.up_move), 8)? as i8;
        if up == -128 {
            up = -127;
        }
        to.up_move = up;

        to.buttons = reader.read_delta_key(key, i32::from(from.buttons), 8)? as u8;
        to.wbuttons = reader.read_delta_key(key, i32::from(from.wbuttons), 8)? as u8;
        to.weapon = reader.read_delta_key(key, i32::from(from.weapon), 8)? as u8;
        to.flags = reader.read_delta_key(key, i32::from(from.flags), 8)? as u8;
        to.double_tap = (reader.read_delta_key(key, i32::from(from.double_tap), 3)? as u8) & 0x7;
        to.ident_client = reader.read_delta_key(key, i32::from(from.ident_client), 8)? as u8;
    }

    Ok(to)
}

/// Write a delta-compressed `entityState_t` (`MSG_WriteDeltaEntity`) from pre-marshaled raw
/// 32-bit netfield arrays (`from_raw` -> `to_raw`).
///
/// Callers encoding the same `EntityState` across many clients can marshal `to.raw_fields()` once
/// per tick and pass it here to avoid repeated 71-field marshaling.
pub fn write_delta_entity_raw(
    writer: &mut MsgWriter,
    from_raw: &[u32; ENTITY_RAW_FIELDS],
    to_raw: &[u32; ENTITY_RAW_FIELDS],
    to_number: i32,
    force: bool,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    let fields = profile.entity_state_fields();
    let entity_num_bits = profile.entity_num_bits();
    let max_gentities = profile.max_gentities() as i32;
    if to_number < 0 || to_number >= max_gentities {
        return Err(NetError::Protocol(format!(
            "write_delta_entity: bad entity number {to_number}"
        )));
    }

    if from_raw == to_raw {
        if !force {
            return Ok(());
        }
        writer.write_bits_bitstream(to_number, entity_num_bits)?;
        writer.write_zero_bits(2)?; // not removed, no delta
        return Ok(());
    }

    let mut lc = 0usize;
    for i in (0..fields.len()).rev() {
        if from_raw[i] != to_raw[i] {
            lc = i + 1;
            break;
        }
    }

    writer.write_bits_bitstream(to_number, entity_num_bits)?;
    writer.write_bit(false)?; // not removed
    writer.write_bit(true)?; // has delta
    writer.write_byte_huff(lc as u8)?;

    let mut zero_run = 0usize;
    for (i, field) in fields[..lc].iter().enumerate() {
        let fv = from_raw[i];
        let tv = to_raw[i];
        if fv == tv {
            zero_run += 1;
            continue;
        }
        if zero_run != 0 {
            writer.write_zero_bits(zero_run)?;
            zero_run = 0;
        }
        writer.write_bit(true)?;
        if field.bits == 0 {
            let full = f32::from_bits(tv);
            if full == 0.0 {
                writer.write_bit(false)?;
            } else {
                writer.write_bit(true)?;
                if let Some(biased) = quantize_small_float(full) {
                    writer.write_bit(false)?;
                    writer.write_bits_bitstream(biased, FLOAT_INT_BITS)?;
                } else {
                    writer.write_bit(true)?;
                    writer.write_bits_bitstream(tv as i32, 32)?;
                }
            }
        } else if tv == 0 {
            writer.write_bit(false)?;
        } else {
            writer.write_bit(true)?;
            writer.write_bits_bitstream(tv as i32, field.bits)?;
        }
    }
    debug_assert_eq!(zero_run, 0);

    Ok(())
}

/// Write a delta-compressed `entityState_t` (`MSG_WriteDeltaEntity`).
///
/// Passing `to = None` emits a remove record for `from.number`.
pub fn write_delta_entity(
    writer: &mut MsgWriter,
    from: &EntityState,
    to: Option<&EntityState>,
    force: bool,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    let entity_num_bits = profile.entity_num_bits();
    let max_gentities = profile.max_gentities() as i32;
    let Some(to) = to else {
        writer.write_bits_bitstream(from.number, entity_num_bits)?;
        writer.write_bit(true)?; // remove
        return Ok(());
    };

    if to.number < 0 || to.number >= max_gentities {
        return Err(NetError::Protocol(format!(
            "write_delta_entity: bad entity number {}",
            to.number
        )));
    }

    // Fast path for unchanged entities: avoid copying/scanning 71 fields.
    if from == to {
        if !force {
            return Ok(());
        }
        writer.write_bits_bitstream(to.number, entity_num_bits)?;
        writer.write_bit(false)?; // not removed
        writer.write_bit(false)?; // no delta
        return Ok(());
    }

    let from_raw = from.raw_fields();
    let to_raw = to.raw_fields();
    write_delta_entity_raw(writer, &from_raw, &to_raw, to.number, force, profile)
}

/// Exact Protocol 84 bitstream cost (in bits) of [`write_delta_entity_raw`] for `from_raw ->
/// to_raw` computed directly from static Huffman code lengths with zero buffer writes.
///
/// Returns `None` if `to_number` is outside `0..profile.max_gentities()`.
#[must_use]
pub fn delta_entity_bit_len_raw(
    from_raw: &[u32; ENTITY_RAW_FIELDS],
    to_raw: &[u32; ENTITY_RAW_FIELDS],
    to_number: i32,
    force: bool,
    profile: ProtocolProfile,
) -> Option<usize> {
    let fields = profile.entity_state_fields();
    let entity_num_bits = profile.entity_num_bits();
    let max_gentities = profile.max_gentities() as i32;
    if to_number < 0 || to_number >= max_gentities {
        return None;
    }

    if from_raw == to_raw {
        if !force {
            return Some(0);
        }
        let huff = msg_huffman_codec();
        return Some(huff_bits_len(huff, to_number, entity_num_bits) + 2);
    }

    let huff = msg_huffman_codec();

    let mut lc = 0usize;
    for i in (0..fields.len()).rev() {
        if from_raw[i] != to_raw[i] {
            lc = i + 1;
            break;
        }
    }

    let mut bits = huff_bits_len(huff, to_number, entity_num_bits) + 2 + huff.bit_len(lc as u8);
    for (i, field) in fields[..lc].iter().enumerate() {
        let fv = from_raw[i];
        let tv = to_raw[i];
        if fv == tv {
            bits += 1;
            continue;
        }
        bits += 1;
        if field.bits == 0 {
            let full = f32::from_bits(tv);
            if full == 0.0 {
                bits += 1;
            } else {
                bits += 1;
                if let Some(biased) = quantize_small_float(full) {
                    bits += 1 + huff_bits_len(huff, biased, FLOAT_INT_BITS);
                } else {
                    bits += 1 + huff_bits_len(huff, tv as i32, 32);
                }
            }
        } else if tv == 0 {
            bits += 1;
        } else {
            bits += 1 + huff_bits_len(huff, tv as i32, field.bits);
        }
    }

    Some(bits)
}

/// Exact Protocol 84 bitstream cost (in bits) of [`write_delta_entity`] for `from -> Some(to)`
/// computed directly from static Huffman code lengths with zero buffer writes.
///
/// Returns `None` if `to.number` is outside `0..profile.max_gentities()`.
#[must_use]
pub fn delta_entity_bit_len(
    from: &EntityState,
    to: &EntityState,
    force: bool,
    profile: ProtocolProfile,
) -> Option<usize> {
    let entity_num_bits = profile.entity_num_bits();
    let max_gentities = profile.max_gentities() as i32;
    if to.number < 0 || to.number >= max_gentities {
        return None;
    }

    if from == to {
        if !force {
            return Some(0);
        }
        let huff = msg_huffman_codec();
        return Some(huff_bits_len(huff, to.number, entity_num_bits) + 2);
    }

    let from_raw = from.raw_fields();
    let to_raw = to.raw_fields();
    delta_entity_bit_len_raw(&from_raw, &to_raw, to.number, force, profile)
}

#[inline]
fn huff_bits_len(huff: &StaticHuffCodec, value: i32, bits: i32) -> usize {
    let mut width: usize = if bits == 0 {
        32
    } else if bits < 0 {
        (-bits) as usize
    } else {
        bits as usize
    };
    let mask: u32 = if width == 32 {
        u32::MAX
    } else {
        (1u32 << width) - 1
    };
    let mut uval = (value as u32) & mask;
    let mut total = 0usize;
    if (width & 7) != 0 {
        let nbits = width & 7;
        total += nbits;
        uval >>= nbits;
        width -= nbits;
    }
    while width > 0 {
        total += huff.bit_len((uval & 0xff) as u8);
        uval >>= 8;
        width -= 8;
    }
    total
}

/// Apply delta-compressed `entityState_t` fields into `out` after the entity number and a `false`
/// remove bit have already been consumed from `reader`.
pub(crate) fn read_delta_entity_after_remove_bit(
    reader: &mut MsgReader<'_>,
    out: &mut EntityState,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    // Check delta bit.
    if !reader.read_bit()? {
        return Ok(());
    }

    let fields = profile.entity_state_fields();
    let lc = usize::from(reader.read_byte_huff()?);
    if lc > fields.len() {
        return Err(NetError::Protocol(format!(
            "invalid entityState field count {lc} (max {})",
            fields.len()
        )));
    }

    let mut i = 0usize;
    while let Some(skip) = reader.scan_next_one_bit(lc - i)? {
        i += skip;
        let field = &fields[i];
        if field.bits == 0 {
            if !reader.read_bit()? {
                out.set_field_raw(i, 0.0f32.to_bits());
            } else if !reader.read_bit()? {
                let trunc = reader.read_bits_bitstream(FLOAT_INT_BITS)? - FLOAT_INT_BIAS;
                out.set_field_raw(i, (trunc as f32).to_bits());
            } else {
                let bits = reader.read_bits_bitstream(32)? as u32;
                out.set_field_raw(i, bits);
            }
        } else if !reader.read_bit()? {
            out.set_field_raw(i, 0);
        } else {
            let val = reader.read_bits_bitstream(field.bits)? as u32;
            out.set_field_raw(i, val);
        }
        i += 1;
    }

    Ok(())
}

/// Read a delta-compressed `entityState_t` (`MSG_ReadDeltaEntity`) directly into `out` after
/// `number` has already been read from `reader`.
///
/// Returns `Ok(true)` if the entity is present (writing the decoded state into `out`), or
/// `Ok(false)` when the wire remove bit is set (leaving `out` untouched).
pub fn read_delta_entity_into(
    reader: &mut MsgReader<'_>,
    from: &EntityState,
    number: i32,
    profile: ProtocolProfile,
    out: &mut EntityState,
) -> Result<bool, NetError> {
    if number < 0 || number >= profile.max_gentities() as i32 {
        return Err(NetError::Protocol(format!(
            "read_delta_entity: bad entity number {number}"
        )));
    }

    // Check remove bit.
    if reader.read_bit()? {
        return Ok(false);
    }

    *out = *from;
    out.number = number;
    read_delta_entity_after_remove_bit(reader, out, profile)?;
    Ok(true)
}

/// Read a delta-compressed `entityState_t` (`MSG_ReadDeltaEntity`) after `number` has already been
/// read from `reader`.
///
/// Returns `Ok(None)` without initializing an `EntityState` when the wire remove bit is set.
pub(crate) fn read_delta_entity_opt(
    reader: &mut MsgReader<'_>,
    from: &EntityState,
    number: i32,
    profile: ProtocolProfile,
) -> Result<Option<EntityState>, NetError> {
    if number < 0 || number >= profile.max_gentities() as i32 {
        return Err(NetError::Protocol(format!(
            "read_delta_entity: bad entity number {number}"
        )));
    }

    // Check remove bit.
    if reader.read_bit()? {
        return Ok(None);
    }

    let mut to = *from;
    to.number = number;
    read_delta_entity_after_remove_bit(reader, &mut to, profile)?;
    Ok(Some(to))
}

/// Read a delta-compressed `entityState_t` (`MSG_ReadDeltaEntity`) after `number` has already been
/// read from `reader`.
///
/// If the entity was delta-removed, returns an `EntityState` with
/// `number == profile.entitynum_none()`.
pub fn read_delta_entity(
    reader: &mut MsgReader<'_>,
    from: &EntityState,
    number: i32,
    profile: ProtocolProfile,
) -> Result<EntityState, NetError> {
    Ok(
        read_delta_entity_opt(reader, from, number, profile)?.unwrap_or(EntityState {
            number: profile.entitynum_none(),
            ..EntityState::default()
        }),
    )
}

/// Write a delta-compressed `playerState_t` (`MSG_WriteDeltaPlayerstate`).
pub fn write_delta_playerstate(
    writer: &mut MsgWriter,
    from: Option<&PlayerState>,
    to: &PlayerState,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    let dummy = PlayerState::default();
    let from = from.unwrap_or(&dummy);
    let fields = profile.player_state_fields();

    let from_raw = from.raw_fields();
    let to_raw = to.raw_fields();
    let mut lc = 0usize;
    if from_raw != to_raw {
        for i in (0..fields.len()).rev() {
            if from_raw[i] != to_raw[i] {
                lc = i + 1;
                break;
            }
        }
    }

    writer.write_byte_huff(lc as u8)?;

    let mut zero_run = 0usize;
    for (i, field) in fields[..lc].iter().enumerate() {
        let fv = from_raw[i];
        let tv = to_raw[i];
        if fv == tv {
            zero_run += 1;
            continue;
        }
        if zero_run != 0 {
            writer.write_zero_bits(zero_run)?;
            zero_run = 0;
        }
        writer.write_bit(true)?;
        if field.bits == 0 {
            let full = f32::from_bits(tv);
            if let Some(biased) = quantize_small_float(full) {
                writer.write_bit(false)?;
                writer.write_bits_bitstream(biased, FLOAT_INT_BITS)?;
            } else {
                writer.write_bit(true)?;
                writer.write_bits_bitstream(tv as i32, 32)?;
            }
        } else {
            writer.write_bits_bitstream(tv as i32, field.bits)?;
        }
    }
    debug_assert_eq!(zero_run, 0);

    // Infrequent arrays: stats, persistant, holdable, powerups.
    let stats_bits = diff_mask_i16(&from.stats, &to.stats);
    let pers_bits = diff_mask_i16(&from.persistant, &to.persistant);
    let hold_bits = diff_mask_i16(&from.holdable, &to.holdable);
    let power_bits = diff_mask_i32(&from.powerups, &to.powerups);

    if stats_bits != 0 || pers_bits != 0 || hold_bits != 0 || power_bits != 0 {
        writer.write_bit(true)?;
        write_delta_array_i16(writer, stats_bits, &to.stats)?;
        write_delta_array_i16(writer, pers_bits, &to.persistant)?;
        write_delta_array_i16(writer, hold_bits, &to.holdable)?;
        if power_bits != 0 {
            writer.write_bit(true)?;
            writer.write_short(power_bits as i16)?;
            let mut bits = power_bits;
            while bits != 0 {
                let i = bits.trailing_zeros() as usize;
                writer.write_long(to.powerups[i])?;
                bits &= bits - 1;
            }
        } else {
            writer.write_bit(false)?;
        }
    } else {
        writer.write_bit(false)?;
    }

    // Reserve ammo: 4 groups of 16 shorts with one outer changed bit.
    let mut ammo_bits = [0u16; 4];
    for (g, mask) in ammo_bits.iter_mut().enumerate() {
        let base = g * 16;
        *mask = diff_mask_i16(&from.ammo[base..base + 16], &to.ammo[base..base + 16]);
    }
    if ammo_bits.iter().any(|&m| m != 0) {
        writer.write_bit(true)?;
        for (g, &mask) in ammo_bits.iter().enumerate() {
            let base = g * 16;
            write_delta_array_i16(writer, mask, &to.ammo[base..base + 16])?;
        }
    } else {
        writer.write_bit(false)?;
    }

    // Clip ammo: 4 groups of 16 shorts (no outer bit in Protocol 84).
    for g in 0..4 {
        let base = g * 16;
        let mask = diff_mask_i16(
            &from.ammoclip[base..base + 16],
            &to.ammoclip[base..base + 16],
        );
        write_delta_array_i16(writer, mask, &to.ammoclip[base..base + 16])?;
    }

    Ok(())
}

/// Read a delta-compressed `playerState_t` (`MSG_ReadDeltaPlayerstate`).
pub fn read_delta_playerstate(
    reader: &mut MsgReader<'_>,
    from: Option<&PlayerState>,
    profile: ProtocolProfile,
) -> Result<PlayerState, NetError> {
    let mut to = from.cloned().unwrap_or_default();
    let fields = profile.player_state_fields();

    let lc = usize::from(reader.read_byte_huff()?);
    if lc > fields.len() {
        return Err(NetError::Protocol(format!(
            "invalid playerState field count {lc} (max {})",
            fields.len()
        )));
    }

    let mut i = 0usize;
    while let Some(skip) = reader.scan_next_one_bit(lc - i)? {
        i += skip;
        let field = &fields[i];
        if field.bits == 0 {
            if !reader.read_bit()? {
                let trunc = reader.read_bits_bitstream(FLOAT_INT_BITS)? - FLOAT_INT_BIAS;
                to.set_field_raw(i, (trunc as f32).to_bits());
            } else {
                let bits = reader.read_bits_bitstream(32)? as u32;
                to.set_field_raw(i, bits);
            }
        } else {
            let val = reader.read_bits_bitstream(field.bits)? as u32;
            to.set_field_raw(i, val);
        }
        i += 1;
    }

    // Infrequent arrays.
    if reader.read_bit()? {
        read_delta_array_i16(reader, &mut to.stats)?;
        read_delta_array_i16(reader, &mut to.persistant)?;
        read_delta_array_i16(reader, &mut to.holdable)?;
        if reader.read_bit()? {
            let mut bits = reader.read_short()? as u16;
            while bits != 0 {
                let i = bits.trailing_zeros() as usize;
                to.powerups[i] = reader.read_long()?;
                bits &= bits - 1;
            }
        }
    }

    // Reserve ammo (outer bit + 4 groups of 16 shorts).
    if reader.read_bit()? {
        for g in 0..4 {
            let base = g * 16;
            read_delta_array_i16(reader, &mut to.ammo[base..base + 16])?;
        }
    }

    // Clip ammo (4 groups of 16 shorts, no outer bit).
    for g in 0..4 {
        let base = g * 16;
        read_delta_array_i16(reader, &mut to.ammoclip[base..base + 16])?;
    }

    Ok(to)
}

fn quantize_small_float(full: f32) -> Option<i32> {
    if !full.is_finite() {
        return None;
    }
    let min_val = (-FLOAT_INT_BIAS) as f32;
    let max_val = FLOAT_INT_BIAS as f32;
    if full < min_val || full >= max_val {
        return None;
    }
    let trunc = full as i32;
    if (trunc as f32) == full {
        let biased = trunc + FLOAT_INT_BIAS;
        if (0..(1 << FLOAT_INT_BITS)).contains(&biased) {
            return Some(biased);
        }
    }
    None
}

fn diff_mask_i16(from: &[i16], to: &[i16]) -> u16 {
    let mut mask = 0u16;
    for (i, (&a, &b)) in from.iter().zip(to.iter()).enumerate() {
        if a != b {
            mask |= 1u16 << i;
        }
    }
    mask
}

fn diff_mask_i32(from: &[i32], to: &[i32]) -> u16 {
    let mut mask = 0u16;
    for (i, (&a, &b)) in from.iter().zip(to.iter()).enumerate() {
        if a != b {
            mask |= 1u16 << i;
        }
    }
    mask
}

fn write_delta_array_i16(
    writer: &mut MsgWriter,
    mask: u16,
    values: &[i16],
) -> Result<(), NetError> {
    if mask != 0 {
        writer.write_bit(true)?;
        writer.write_short(mask as i16)?;
        let mut bits = mask;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            writer.write_short(values[i])?;
            bits &= bits - 1;
        }
    } else {
        writer.write_bit(false)?;
    }
    Ok(())
}

fn read_delta_array_i16(reader: &mut MsgReader<'_>, values: &mut [i16]) -> Result<(), NetError> {
    if reader.read_bit()? {
        let mut bits = reader.read_short()? as u16;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            values[i] = reader.read_short()?;
            bits &= bits - 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use glam::Vec3;

    use super::*;
    use crate::msg::angle2short;
    use crate::protocol::{
        GENTITYNUM_BITS, MAX_HOLDABLE, MAX_PERSISTANT, MAX_POWERUPS, MAX_STATS, MAX_WEAPONS,
        NATIVE_ENTITYNUM_NONE, NATIVE_GENTITYNUM_BITS, Trajectory, TrajectoryType, buttons,
    };

    #[test]
    fn delta_usercmd_roundtrip() {
        let from = UserCmd {
            server_time: 1000,
            buttons: buttons::BUTTON_SPRINT,
            wbuttons: 0,
            weapon: 3,
            flags: 0,
            angles: [i32::from(angle2short(0.0)), i32::from(angle2short(90.0)), 0],
            forward_move: 127,
            right_move: 0,
            up_move: 0,
            double_tap: 0,
            ident_client: 0,
        };
        let to = UserCmd {
            server_time: 1016,
            buttons: buttons::BUTTON_ATTACK | buttons::BUTTON_SPRINT,
            wbuttons: buttons::WBUTTON_LEANLEFT,
            weapon: 8,
            flags: 2,
            angles: [
                i32::from(angle2short(-15.0) as u16),
                i32::from(angle2short(135.0) as u16),
                0,
            ],
            forward_move: 127,
            right_move: -64,
            up_move: 127,
            double_tap: 3,
            ident_client: 7,
        };
        let key = 0x5A5A_1234;
        let mut w = MsgWriter::new(256);
        write_delta_usercmd_key(&mut w, key, &from, &to).unwrap();
        let bytes = w.into_bytes();

        let mut r = MsgReader::new(&bytes);
        let decoded = read_delta_usercmd_key(&mut r, key, &from).unwrap();
        assert_eq!(decoded, to);
    }

    #[test]
    fn delta_entity_and_playerstate_roundtrip() {
        let profile = ProtocolProfile::EtLegacy;
        let base_ent = EntityState::default();
        let ent = EntityState {
            number: 42,
            e_type: 1,
            e_flags: 0x0012_3456,
            pos: Trajectory {
                tr_type: TrajectoryType::Linear,
                tr_type_raw: TrajectoryType::Linear.as_i32(),
                tr_time: 5000,
                tr_duration: 0,
                tr_base: Vec3::new(128.0, -256.5, 64.0),
                tr_delta: Vec3::new(10.0, 0.0, -5.25),
            },
            modelindex: 311,
            weapon: 12,
            ai_state: 2,
            ..EntityState::default()
        };

        let mut w = MsgWriter::new(1024);
        write_delta_entity(&mut w, &base_ent, Some(&ent), true, profile).unwrap();
        let bytes = w.into_bytes();

        let mut r = MsgReader::new(&bytes);
        let num = r.read_bits(GENTITYNUM_BITS).unwrap();
        assert_eq!(num, 42);
        let decoded_ent = read_delta_entity(&mut r, &base_ent, num, profile).unwrap();
        assert_eq!(decoded_ent, ent);

        let mut stats = [0i16; MAX_STATS];
        stats[0] = 100;
        let mut persistant = [0i16; MAX_PERSISTANT];
        persistant[1] = 2;
        let mut holdable = [0i16; MAX_HOLDABLE];
        holdable[3] = 1;
        let mut powerups = [0i32; MAX_POWERUPS];
        powerups[4] = 99999;
        let mut ammo = [0i16; MAX_WEAPONS];
        ammo[8] = 90;
        ammo[55] = 4;
        let mut ammoclip = [0i16; MAX_WEAPONS];
        ammoclip[8] = 30;
        ammoclip[63] = 1;

        let ps = PlayerState {
            command_time: 12345,
            pm_type: 0,
            pm_time: -250,
            origin: Vec3::new(512.0, -1024.25, 32.0),
            velocity: Vec3::new(220.0, -15.5, 0.0),
            viewangles: Vec3::new(-10.5, 180.0, 0.0),
            viewheight: -12,
            weapon: 8,
            stats,
            persistant,
            holdable,
            powerups,
            ammo,
            ammoclip,
            ..PlayerState::default()
        };

        let mut w2 = MsgWriter::new(1024);
        write_delta_playerstate(&mut w2, None, &ps, profile).unwrap();
        let ps_bytes = w2.into_bytes();

        let mut r2 = MsgReader::new(&ps_bytes);
        let decoded_ps = read_delta_playerstate(&mut r2, None, profile).unwrap();
        assert_eq!(decoded_ps, ps);
    }

    #[test]
    fn delta_entity_native_13bit_indices_and_removal() {
        let native = ProtocolProfile::EtGoldNative;
        let base_ent = EntityState::default();
        let ent = EntityState {
            number: 5000,
            e_type: 1,
            other_entity_num: 6123,
            other_entity_num2: 8190,
            ground_entity_num: NATIVE_ENTITYNUM_NONE,
            client_num: 127,
            ..EntityState::default()
        };

        // Classic profiles reject entity numbers >= 1024.
        for classic in [ProtocolProfile::Et260b, ProtocolProfile::EtLegacy] {
            let mut w_bad = MsgWriter::new(256);
            assert!(matches!(
                write_delta_entity(&mut w_bad, &base_ent, Some(&ent), true, classic),
                Err(NetError::Protocol(_))
            ));
        }

        // Native profile round-trips 13-bit entity numbers and entity-ref fields.
        let mut w = MsgWriter::new(1024);
        write_delta_entity(&mut w, &base_ent, Some(&ent), true, native).unwrap();
        write_delta_entity(&mut w, &ent, None, true, native).unwrap();
        let bytes = w.into_bytes();

        let mut r = MsgReader::new(&bytes);
        let num = r.read_bits(NATIVE_GENTITYNUM_BITS).unwrap();
        assert_eq!(num, 5000);
        let decoded = read_delta_entity(&mut r, &base_ent, num, native).unwrap();
        assert_eq!(decoded, ent);

        let rem_num = r.read_bits(NATIVE_GENTITYNUM_BITS).unwrap();
        assert_eq!(rem_num, 5000);
        let removed = read_delta_entity(&mut r, &ent, rem_num, native).unwrap();
        assert_eq!(removed.number, NATIVE_ENTITYNUM_NONE);

        // PlayerState ground_entity_num also uses 13 bits in EtGoldNative.
        let ps = PlayerState {
            client_num: 127,
            ground_entity_num: NATIVE_ENTITYNUM_NONE,
            ..PlayerState::default()
        };
        let mut w_ps = MsgWriter::new(512);
        write_delta_playerstate(&mut w_ps, None, &ps, native).unwrap();
        let ps_bytes = w_ps.into_bytes();
        let decoded_ps =
            read_delta_playerstate(&mut MsgReader::new(&ps_bytes), None, native).unwrap();
        assert_eq!(decoded_ps, ps);
    }

    #[test]
    fn delta_entity_equal_fast_path_emits_zero_bits_when_unforced_and_nodelta_when_forced() {
        for profile in [ProtocolProfile::EtLegacy, ProtocolProfile::EtGoldNative] {
            let num = if profile.is_native() { 4096 } else { 77 };
            let ent = EntityState {
                number: num,
                e_type: 1,
                pos: Trajectory {
                    tr_type: TrajectoryType::Linear,
                    tr_type_raw: TrajectoryType::Linear.as_i32(),
                    tr_time: 1234,
                    tr_base: Vec3::new(12.0, -34.5, 56.25),
                    ..Trajectory::default()
                },
                weapon: 8,
                ..EntityState::default()
            };

            // `!force && from == to` must emit 0 bits and leave cursor untouched.
            let mut w_unforced = MsgWriter::new(128);
            write_delta_entity(&mut w_unforced, &ent, Some(&ent), false, profile).unwrap();
            assert_eq!(w_unforced.bit_pos(), 0);
            assert!(w_unforced.is_empty());

            // `force && from == to` must emit `number` (entity_num_bits) + `0` + `0` and decode
            // back identically.
            let mut w_expected = MsgWriter::new(128);
            w_expected
                .write_bits(num, profile.entity_num_bits())
                .unwrap();
            w_expected.write_bit(false).unwrap();
            w_expected.write_bit(false).unwrap();

            let mut w_forced = MsgWriter::new(128);
            write_delta_entity(&mut w_forced, &ent, Some(&ent), true, profile).unwrap();
            assert_eq!(w_forced.bit_pos(), w_expected.bit_pos());
            let forced_bytes = w_forced.into_bytes();
            assert_eq!(forced_bytes, w_expected.into_bytes());
            let mut r = MsgReader::new(&forced_bytes);
            let read_num = r.read_bits(profile.entity_num_bits()).unwrap();
            assert_eq!(read_num, num);
            assert_eq!(
                read_delta_entity(&mut r, &ent, read_num, profile).unwrap(),
                ent
            );

            // Equal fields with different `from.number` still respects `!force` / `force`.
            let mut diff_num = ent;
            diff_num.number = num + 1;
            let mut w_diff_num = MsgWriter::new(128);
            write_delta_entity(&mut w_diff_num, &ent, Some(&diff_num), false, profile).unwrap();
            assert_eq!(w_diff_num.bit_pos(), 0);
        }
    }

    #[test]
    fn raw_delta_helpers_and_huff_byte_fast_paths_are_bit_exact() {
        assert_eq!(
            EntityState::default().raw_fields(),
            crate::protocol::ZERO_ENTITY_RAW_FIELDS
        );

        let from = EntityState {
            number: 12,
            e_type: 1,
            pos: Trajectory {
                tr_type: TrajectoryType::Interpolate,
                tr_type_raw: TrajectoryType::Interpolate.as_i32(),
                tr_time: 1000,
                tr_base: Vec3::new(10.0, -20.5, 30.0),
                tr_delta: Vec3::new(1.0, 2.0, 0.0),
                ..Trajectory::default()
            },
            weapon: 5,
            ..EntityState::default()
        };
        let to = EntityState {
            number: 12,
            e_type: 1,
            e_flags: 0x0001_0004,
            pos: Trajectory {
                tr_type: TrajectoryType::LinearStop,
                tr_type_raw: TrajectoryType::LinearStop.as_i32(),
                tr_time: 1050,
                tr_duration: 250,
                tr_base: Vec3::new(14.0, -20.5, 30.25),
                tr_delta: Vec3::new(100.0, 0.0, -12.0),
            },
            weapon: 8,
            ai_state: 1,
            ..EntityState::default()
        };
        let mut from_raw = [0u32; ENTITY_RAW_FIELDS];
        from.raw_fields_into(&mut from_raw);
        let to_raw = to.raw_fields();

        for profile in [ProtocolProfile::EtLegacy, ProtocolProfile::EtGoldNative] {
            for force in [false, true] {
                assert_eq!(
                    delta_entity_bit_len_raw(&from_raw, &to_raw, to.number, force, profile),
                    delta_entity_bit_len(&from, &to, force, profile)
                );

                let mut w_std = MsgWriter::new(512);
                write_delta_entity(&mut w_std, &from, Some(&to), force, profile).unwrap();
                let mut w_raw = MsgWriter::new(512);
                write_delta_entity_raw(&mut w_raw, &from_raw, &to_raw, to.number, force, profile)
                    .unwrap();
                assert_eq!(w_raw.bit_pos(), w_std.bit_pos());
                assert_eq!(w_raw.into_bytes(), w_std.into_bytes());
            }
        }

        let mut wb = MsgWriter::new(1024);
        for b in 0u8..=255 {
            wb.write_byte_huff(b).unwrap();
        }
        let bytes = wb.into_bytes();
        let mut rb = MsgReader::new(&bytes);
        for b in 0u8..=255 {
            assert_eq!(rb.read_byte_huff().unwrap(), b);
        }
    }
}
