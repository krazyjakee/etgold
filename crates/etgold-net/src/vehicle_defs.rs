//! Data-driven vehicle definition configstring and `EntityState` wire helpers (#168).
//!
//! Synchronizes `VehicleDefId -> (name, vfs_path, content_hash)` from server to client across
//! reserved `EtGoldNative` configstrings (`CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END`, slots
//! `48..64`, strictly above `CS_UPGRADERANGE = 44` and below `CS_MODELS = 64`), and encodes /
//! decodes `VehicleDefId` in `EntityState::modelindex` while preserving bit-exact backwards
//! compatibility with existing Tank (`id 0 -> modelindex 1`) and Transport Truck
//! (`id 1 -> modelindex 2`) snapshots.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::msg::MAX_STRING_CHARS;
use crate::protocol::{EntityState, MAX_CONFIGSTRINGS};
use crate::vehicle::ET_VEHICLE;

/// First reserved `EtGoldNative` configstring slot for data-driven vehicle definitions (`48..64`).
///
/// Sits strictly above stock `CS_UPGRADERANGE = 44` (with 3 spare scalar slots) and strictly
/// below `CS_MODELS = 64`, avoiding any collision with Classic Protocol 84, Territory (`943..960`),
/// or `CS_PLAYERS_EXT` (`960..1024`).
pub const CS_VEHICLE_DEFS_BASE: u16 = 48;

/// Number of configstring slots reserved for chunked vehicle definition tables (`48..64`).
pub const MAX_VEHICLE_DEF_CS_SLOTS: usize = 16;

/// Exclusive end of the vehicle definition configstring slot range (`64 == CS_MODELS`).
pub const CS_VEHICLE_DEFS_END: u16 = CS_VEHICLE_DEFS_BASE + MAX_VEHICLE_DEF_CS_SLOTS as u16;

/// Maximum byte budget per emitted vehicle-definition configstring (safely under
/// `MAX_STRING_CHARS = 1024`).
pub const MAX_VEHICLE_DEF_CONFIGSTRING_BYTES: usize = 960;

/// Wire schema version prefix carried at the start of every non-empty vehicle-def configstring.
pub const VEHICLE_DEF_WIRE_PREFIX: &str = "vd1";

/// Maximum vehicle definition count encodable on the wire (`0..=254`, mapping to `modelindex`
/// `1..=255` so both `VehicleNetState::vehicle_type_id: u8` and 9-bit `EntityState::modelindex`
/// preserve every ID with `0` reserved as unset).
pub const MAX_WIRE_VEHICLE_DEFS: usize = 255;

/// Built-in Battle Tank definition ID (`0`), encoded on the wire as `modelindex = 1`.
pub const WIRE_VEHICLE_DEF_TANK: u16 = 0;

/// Built-in Transport Truck definition ID (`1`), encoded on the wire as `modelindex = 2`.
pub const WIRE_VEHICLE_DEF_TRANSPORT_TRUCK: u16 = 1;

/// Maximum length of a sanitized vehicle identifier on the wire.
const MAX_WIRE_NAME_LEN: usize = 48;
/// Maximum length of a sanitized VFS path on the wire.
const MAX_WIRE_VFS_PATH_LEN: usize = 128;
/// Maximum length of a lowercase hex content hash (supports CRC32/FNV-64/MD5/SHA-256).
const MAX_WIRE_HASH_LEN: usize = 64;

const _: () = assert!(
    CS_VEHICLE_DEFS_BASE > 44
        && CS_VEHICLE_DEFS_END <= 64
        && (CS_VEHICLE_DEFS_END as usize) <= MAX_CONFIGSTRINGS,
    "CS_VEHICLE_DEFS range must stay cleanly within 45..64"
);
const _: () = assert!(
    MAX_VEHICLE_DEF_CONFIGSTRING_BYTES < MAX_STRING_CHARS,
    "vehicle def configstring budget must stay strictly below MAX_STRING_CHARS"
);

/// One server-to-client vehicle definition directory entry
/// (`id -> (name, vfs_path, content_hash)`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VehicleDefWireEntry {
    /// Stable registry definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub id: u16,
    /// Normalized lowercase vehicle name (`[a-z0-9_-]`).
    pub name: String,
    /// Sanitized relative VFS path to the `.vehicle.toml` file (e.g. `vehicles/jeep.vehicle.toml`).
    pub vfs_path: String,
    /// Lowercase hexadecimal content hash used to verify client/server `sv_pure` parity.
    pub content_hash: String,
}

/// Errors produced when encoding or decoding vehicle definition configstrings.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VehicleDefWireError {
    /// Entry field failed sanitization or bounds checks.
    #[error("invalid vehicle definition wire entry: {0}")]
    InvalidEntry(String),
    /// Malformed or oversized configstring payload.
    #[error("malformed vehicle definition configstring: {0}")]
    MalformedPayload(String),
    /// Duplicate definition ID across entries.
    #[error("duplicate vehicle definition wire id {0}")]
    DuplicateId(u16),
    /// Duplicate normalized vehicle name across entries.
    #[error("duplicate vehicle definition wire name '{0}'")]
    DuplicateName(String),
    /// Exceeded [`MAX_WIRE_VEHICLE_DEFS`] or [`MAX_VEHICLE_DEF_CS_SLOTS`].
    #[error("vehicle definition wire table capacity exceeded: {0}")]
    CapacityExceeded(String),
}

/// Returns `true` when `index` falls in the reserved `CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END`
/// configstring range (`48..64`).
#[must_use]
pub const fn is_vehicle_def_configstring(index: u16) -> bool {
    index >= CS_VEHICLE_DEFS_BASE && index < CS_VEHICLE_DEFS_END
}

/// Encode a `VehicleDefId` (`0..MAX_WIRE_VEHICLE_DEFS`) into the wire `EntityState::modelindex`
/// (`1 = Tank`, `2 = TransportTruck`, `3+ = custom`; `0` is reserved as unset).
#[must_use]
pub const fn vehicle_def_id_to_modelindex(def_id: u16) -> Option<i32> {
    if (def_id as usize) < MAX_WIRE_VEHICLE_DEFS {
        Some(def_id as i32 + 1)
    } else {
        None
    }
}

/// Decode a wire `EntityState::modelindex` (`1..=255`) into its `VehicleDefId` (`0..=254`).
#[must_use]
pub const fn vehicle_def_id_from_modelindex(modelindex: i32) -> Option<u16> {
    if modelindex >= 1 && (modelindex as usize) <= MAX_WIRE_VEHICLE_DEFS {
        Some((modelindex - 1) as u16)
    } else {
        None
    }
}

/// Encode a `VehicleDefId` into the `u8` `VehicleNetState::vehicle_type_id` byte
/// (`0 -> 1` for Tank, `1 -> 2` for TransportTruck, `2+ -> 3+` for custom vehicles).
#[must_use]
pub const fn vehicle_def_id_to_wire_u8(def_id: u16) -> Option<u8> {
    if (def_id as usize) < MAX_WIRE_VEHICLE_DEFS {
        Some((def_id + 1) as u8)
    } else {
        None
    }
}

/// Decode a `VehicleNetState::vehicle_type_id` wire byte (`1 = Tank`, `2 = TransportTruck`,
/// `3+ = custom`) into a `VehicleDefId` (`0 = Tank`, `1 = TransportTruck`, `2+ = custom`).
#[must_use]
pub const fn vehicle_def_id_from_wire_u8(wire_id: u8) -> Option<u16> {
    if wire_id >= 1 && (wire_id as usize) <= MAX_WIRE_VEHICLE_DEFS {
        // `u16::from` is not callable in a `const fn`; widening `u8 -> u16` is lossless.
        Some((wire_id - 1) as u16)
    } else {
        None
    }
}

/// Write a `VehicleDefId` into an `ET_VEHICLE` [`EntityState::modelindex`].
///
/// Returns `true` if `def_id` fit within `0..MAX_WIRE_VEHICLE_DEFS` and was written.
pub fn encode_entity_vehicle_def_id(es: &mut EntityState, def_id: u16) -> bool {
    let Some(modelindex) = vehicle_def_id_to_modelindex(def_id) else {
        return false;
    };
    es.modelindex = modelindex;
    true
}

/// Read the `VehicleDefId` from an [`EntityState`] if `es.e_type == ET_VEHICLE` and
/// `es.modelindex` holds a valid vehicle definition ID.
#[must_use]
pub const fn decode_entity_vehicle_def_id(es: &EntityState) -> Option<u16> {
    if es.e_type != ET_VEHICLE {
        return None;
    }
    vehicle_def_id_from_modelindex(es.modelindex)
}

fn validate_wire_name(name: &str) -> Result<(), VehicleDefWireError> {
    if name.is_empty() || name.len() > MAX_WIRE_NAME_LEN {
        return Err(VehicleDefWireError::InvalidEntry(format!(
            "name '{name}' must be 1..={MAX_WIRE_NAME_LEN} chars"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(VehicleDefWireError::InvalidEntry(format!(
            "name '{name}' must be lowercase ASCII alnum, '_' or '-'"
        )));
    }
    Ok(())
}

fn validate_wire_vfs_path(path: &str) -> Result<(), VehicleDefWireError> {
    if path.is_empty() || path.len() > MAX_WIRE_VFS_PATH_LEN {
        return Err(VehicleDefWireError::InvalidEntry(format!(
            "vfs_path '{path}' must be 1..={MAX_WIRE_VFS_PATH_LEN} chars"
        )));
    }
    if !path
        .bytes()
        .all(|b| b.is_ascii_graphic() && !matches!(b, b'|' | b';' | b'=' | b'\\' | b':'))
    {
        return Err(VehicleDefWireError::InvalidEntry(format!(
            "vfs_path '{path}' contains forbidden wire or non-ASCII characters"
        )));
    }
    if path.starts_with('/')
        || path.ends_with('/')
        || path
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(VehicleDefWireError::InvalidEntry(format!(
            "vfs_path '{path}' must be a relative '/'-separated path without '..'"
        )));
    }
    Ok(())
}

fn validate_wire_hash(hash: &str) -> Result<(), VehicleDefWireError> {
    if hash.is_empty() || hash.len() > MAX_WIRE_HASH_LEN {
        return Err(VehicleDefWireError::InvalidEntry(format!(
            "content_hash '{hash}' must be 1..={MAX_WIRE_HASH_LEN} hex digits"
        )));
    }
    if !hash
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(VehicleDefWireError::InvalidEntry(format!(
            "content_hash '{hash}' must be lowercase hexadecimal"
        )));
    }
    Ok(())
}

fn validate_entry(entry: &VehicleDefWireEntry) -> Result<(), VehicleDefWireError> {
    if usize::from(entry.id) >= MAX_WIRE_VEHICLE_DEFS {
        return Err(VehicleDefWireError::InvalidEntry(format!(
            "id {} exceeds MAX_WIRE_VEHICLE_DEFS ({MAX_WIRE_VEHICLE_DEFS})",
            entry.id
        )));
    }
    validate_wire_name(&entry.name)?;
    validate_wire_vfs_path(&entry.vfs_path)?;
    validate_wire_hash(&entry.content_hash)?;
    Ok(())
}

/// Encode a set of [`VehicleDefWireEntry`] records into deterministic chunked configstring
/// `(index, payload)` pairs within `CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END`.
///
/// Entries are sorted by ascending `id`, validated for uniqueness and sanitized paths/hashes,
/// and packed under [`MAX_VEHICLE_DEF_CONFIGSTRING_BYTES`] per slot.
///
/// # Errors
/// Returns [`VehicleDefWireError`] if any entry is invalid, duplicated, or overflows the
/// available configstring slots.
pub fn encode_vehicle_def_configstrings(
    entries: &[VehicleDefWireEntry],
) -> Result<Vec<(u16, String)>, VehicleDefWireError> {
    if entries.len() > MAX_WIRE_VEHICLE_DEFS {
        return Err(VehicleDefWireError::CapacityExceeded(format!(
            "{} entries exceed MAX_WIRE_VEHICLE_DEFS ({MAX_WIRE_VEHICLE_DEFS})",
            entries.len()
        )));
    }
    let mut sorted: Vec<&VehicleDefWireEntry> = entries.iter().collect();
    sorted.sort_by_key(|e| e.id);

    let mut seen_ids = BTreeSet::new();
    let mut seen_names = BTreeSet::new();
    for entry in &sorted {
        validate_entry(entry)?;
        if !seen_ids.insert(entry.id) {
            return Err(VehicleDefWireError::DuplicateId(entry.id));
        }
        if !seen_names.insert(entry.name.as_str()) {
            return Err(VehicleDefWireError::DuplicateName(entry.name.clone()));
        }
    }

    if sorted.is_empty() {
        return Ok(Vec::new());
    }

    let mut chunks: Vec<(u16, String)> = Vec::new();
    let mut slot_offset = 0usize;
    let mut current = String::from(VEHICLE_DEF_WIRE_PREFIX);
    let mut current_count = 0usize;

    for entry in sorted {
        let token = format!(
            "|{}={};{};{}",
            entry.id, entry.name, entry.vfs_path, entry.content_hash
        );
        if VEHICLE_DEF_WIRE_PREFIX.len() + token.len() > MAX_VEHICLE_DEF_CONFIGSTRING_BYTES {
            return Err(VehicleDefWireError::InvalidEntry(format!(
                "entry '{}' exceeds single configstring budget \
                 ({MAX_VEHICLE_DEF_CONFIGSTRING_BYTES})",
                entry.name
            )));
        }
        if current_count > 0 && current.len() + token.len() > MAX_VEHICLE_DEF_CONFIGSTRING_BYTES {
            if slot_offset >= MAX_VEHICLE_DEF_CS_SLOTS {
                return Err(VehicleDefWireError::CapacityExceeded(format!(
                    "requires more than {MAX_VEHICLE_DEF_CS_SLOTS} configstring slots"
                )));
            }
            chunks.push((CS_VEHICLE_DEFS_BASE + slot_offset as u16, current));
            slot_offset += 1;
            current = String::from(VEHICLE_DEF_WIRE_PREFIX);
            current_count = 0;
        }
        current.push_str(&token);
        current_count += 1;
    }

    if current_count > 0 {
        if slot_offset >= MAX_VEHICLE_DEF_CS_SLOTS {
            return Err(VehicleDefWireError::CapacityExceeded(format!(
                "requires more than {MAX_VEHICLE_DEF_CS_SLOTS} configstring slots"
            )));
        }
        chunks.push((CS_VEHICLE_DEFS_BASE + slot_offset as u16, current));
    }

    Ok(chunks)
}

/// Parse one vehicle-definition configstring payload (`"vd1|id=name;vfs_path;hash|..."`).
///
/// An empty string cleanly returns `Ok(Vec::new())`.
///
/// # Errors
/// Returns [`VehicleDefWireError`] on oversized, malformed, or unsanitized payloads.
pub fn parse_vehicle_def_configstring(
    value: &str,
) -> Result<Vec<VehicleDefWireEntry>, VehicleDefWireError> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    if value.len() > MAX_STRING_CHARS {
        return Err(VehicleDefWireError::MalformedPayload(format!(
            "payload length {} exceeds MAX_STRING_CHARS ({MAX_STRING_CHARS})",
            value.len()
        )));
    }
    let mut parts = value.split('|');
    let prefix = parts.next().unwrap_or("");
    if prefix != VEHICLE_DEF_WIRE_PREFIX {
        return Err(VehicleDefWireError::MalformedPayload(format!(
            "unexpected wire version prefix '{prefix}' (expected '{VEHICLE_DEF_WIRE_PREFIX}')"
        )));
    }
    let mut out = Vec::new();
    for raw in parts {
        if raw.is_empty() {
            return Err(VehicleDefWireError::MalformedPayload(
                "empty record segment".to_owned(),
            ));
        }
        let (id_str, rest) = raw.split_once('=').ok_or_else(|| {
            VehicleDefWireError::MalformedPayload(format!("record '{raw}' missing '='"))
        })?;
        let id = id_str
            .parse::<u16>()
            .map_err(|_| VehicleDefWireError::MalformedPayload(format!("invalid id '{id_str}'")))?;
        let mut fields = rest.split(';');
        let name = fields.next().unwrap_or("");
        let vfs_path = fields.next().unwrap_or("");
        let content_hash = fields.next().unwrap_or("");
        if fields.next().is_some() {
            return Err(VehicleDefWireError::MalformedPayload(format!(
                "record '{raw}' has extra ';' fields"
            )));
        }
        let entry = VehicleDefWireEntry {
            id,
            name: name.to_owned(),
            vfs_path: vfs_path.to_owned(),
            content_hash: content_hash.to_owned(),
        };
        validate_entry(&entry)?;
        out.push(entry);
    }
    Ok(out)
}

/// Decode and merge all vehicle-definition configstrings from a gamestate or configstring map.
///
/// Ignores indices outside `CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END` and empty slots, rejects
/// duplicate IDs or names across chunks, and returns entries sorted by ascending `id`.
///
/// # Errors
/// Returns [`VehicleDefWireError`] if any slot is malformed or duplicates an ID/name.
pub fn decode_vehicle_def_configstrings<'a>(
    slots: impl IntoIterator<Item = (u16, &'a str)>,
) -> Result<Vec<VehicleDefWireEntry>, VehicleDefWireError> {
    let mut out = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut seen_names = BTreeSet::new();

    for (index, payload) in slots {
        if !is_vehicle_def_configstring(index) || payload.is_empty() {
            continue;
        }
        for entry in parse_vehicle_def_configstring(payload)? {
            if !seen_ids.insert(entry.id) {
                return Err(VehicleDefWireError::DuplicateId(entry.id));
            }
            if !seen_names.insert(entry.name.clone()) {
                return Err(VehicleDefWireError::DuplicateName(entry.name));
            }
            if out.len() >= MAX_WIRE_VEHICLE_DEFS {
                return Err(VehicleDefWireError::CapacityExceeded(format!(
                    "decoded entries exceed MAX_WIRE_VEHICLE_DEFS ({MAX_WIRE_VEHICLE_DEFS})"
                )));
            }
            out.push(entry);
        }
    }
    out.sort_by_key(|e| e.id);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter};
    use crate::protocol::{ProtocolProfile, read_delta_entity, write_delta_entity};
    use crate::vehicle::VehicleNetState;

    #[test]
    fn tank_and_truck_def_ids_preserve_bit_exact_wire_modelindex_and_custom_ids_round_trip() {
        assert_eq!(vehicle_def_id_to_modelindex(WIRE_VEHICLE_DEF_TANK), Some(1));
        assert_eq!(
            vehicle_def_id_to_modelindex(WIRE_VEHICLE_DEF_TRANSPORT_TRUCK),
            Some(2)
        );
        assert_eq!(vehicle_def_id_to_wire_u8(WIRE_VEHICLE_DEF_TANK), Some(1));
        assert_eq!(
            vehicle_def_id_to_wire_u8(WIRE_VEHICLE_DEF_TRANSPORT_TRUCK),
            Some(2)
        );
        assert_eq!(vehicle_def_id_from_modelindex(0), None);
        assert_eq!(vehicle_def_id_from_wire_u8(0), None);

        // Verify full EtGoldNative delta round-trip for Tank (0), Truck (1), Jeep (2), and 254.
        let profile = ProtocolProfile::EtGoldNative;
        for def_id in [0u16, 1, 2, 42, 254] {
            let wire_u8 = vehicle_def_id_to_wire_u8(def_id).expect("valid wire u8");
            let net = VehicleNetState {
                entity_num: 1200 + i32::from(def_id),
                vehicle_type_id: wire_u8,
                health: 180,
                max_health: 180,
                seat_count: 3,
                ..Default::default()
            };
            let es = net.to_entity_state(5_000, 0);
            assert_eq!(decode_entity_vehicle_def_id(&es), Some(def_id));

            let mut writer = MsgWriter::new(MAX_MSGLEN);
            write_delta_entity(
                &mut writer,
                &EntityState::default(),
                Some(&es),
                true,
                profile,
            )
            .expect("delta encode");
            let bytes = writer.into_bytes();
            let mut reader = MsgReader::new(&bytes);
            let num = reader
                .read_bits(profile.entity_num_bits())
                .expect("read entity num");
            let decoded_es = read_delta_entity(&mut reader, &EntityState::default(), num, profile)
                .expect("delta decode");
            assert_eq!(decode_entity_vehicle_def_id(&decoded_es), Some(def_id));

            let decoded_net = VehicleNetState::from_entity_state(&decoded_es).expect("net state");
            assert_eq!(
                vehicle_def_id_from_wire_u8(decoded_net.vehicle_type_id),
                Some(def_id)
            );
        }

        // Non-vehicle entity or unset modelindex returns None.
        let non_veh = EntityState {
            e_type: 1,
            modelindex: 1,
            ..Default::default()
        };
        assert_eq!(decode_entity_vehicle_def_id(&non_veh), None);

        let mut unset_veh = EntityState {
            e_type: ET_VEHICLE,
            modelindex: 0,
            ..Default::default()
        };
        assert_eq!(decode_entity_vehicle_def_id(&unset_veh), None);
        assert!(!encode_entity_vehicle_def_id(&mut unset_veh, 255));
        assert!(encode_entity_vehicle_def_id(&mut unset_veh, 7));
        assert_eq!(decode_entity_vehicle_def_id(&unset_veh), Some(7));
    }

    #[test]
    fn configstring_table_chunks_and_round_trips_deterministically() {
        let mut entries = vec![
            VehicleDefWireEntry {
                id: 1,
                name: "transport_truck".to_owned(),
                vfs_path: "vehicles/transport_truck.vehicle.toml".to_owned(),
                content_hash: "0123456789abcdef".to_owned(),
            },
            VehicleDefWireEntry {
                id: 0,
                name: "tank".to_owned(),
                vfs_path: "vehicles/tank.vehicle.toml".to_owned(),
                content_hash: "fedcba9876543210".to_owned(),
            },
        ];
        // Add enough custom entries to force multi-slot chunking across CS_VEHICLE_DEFS_BASE.
        for i in 2..=30u16 {
            entries.push(VehicleDefWireEntry {
                id: i,
                name: format!("custom_vehicle_{i:02}"),
                vfs_path: format!("vehicles/custom_vehicle_{i:02}.vehicle.toml"),
                content_hash: format!("{i:016x}"),
            });
        }

        let chunks = encode_vehicle_def_configstrings(&entries).expect("encode configstrings");
        assert!(
            chunks.len() >= 2,
            "expected multi-slot chunking, got {} chunk(s)",
            chunks.len()
        );
        for (idx, payload) in &chunks {
            assert!(is_vehicle_def_configstring(*idx));
            assert!(payload.len() <= MAX_VEHICLE_DEF_CONFIGSTRING_BYTES);
        }

        // Include unrelated configstrings to ensure decoder ignores them cleanly.
        let mut wire_slots: Vec<(u16, &str)> =
            vec![(0, "\\mapname\\iron_valley"), (64, "models/x")];
        wire_slots.extend(chunks.iter().map(|(i, s)| (*i, s.as_str())));

        let decoded = decode_vehicle_def_configstrings(wire_slots).expect("decode configstrings");
        let mut expected = entries;
        expected.sort_by_key(|e| e.id);
        assert_eq!(decoded, expected);
    }

    #[test]
    fn rejects_malformed_traversal_and_duplicate_vehicle_def_configstrings() {
        for bad in [
            "vd99|0=tank;vehicles/tank.vehicle.toml;abcd",
            "vd1|0=tank;../escape.toml;abcd",
            "vd1|0=tank;vehicles/tank.vehicle.toml;NOTHEX",
            "vd1|255=oob;vehicles/oob.vehicle.toml;abcd",
            "vd1|0=BadName;vehicles/a.vehicle.toml;abcd",
        ] {
            assert!(parse_vehicle_def_configstring(bad).is_err(), "{bad}");
        }

        // Duplicate ID across two chunks is rejected.
        let dup_slots = [
            (
                CS_VEHICLE_DEFS_BASE,
                "vd1|2=jeep;vehicles/jeep.vehicle.toml;1234abcd",
            ),
            (
                CS_VEHICLE_DEFS_BASE + 1,
                "vd1|2=halftrack;vehicles/halftrack.vehicle.toml;5678abcd",
            ),
        ];
        assert!(matches!(
            decode_vehicle_def_configstrings(dup_slots),
            Err(VehicleDefWireError::DuplicateId(2))
        ));

        // Duplicate name across two chunks is rejected.
        let dup_names = [
            (
                CS_VEHICLE_DEFS_BASE,
                "vd1|2=jeep;vehicles/jeep.vehicle.toml;1234abcd",
            ),
            (
                CS_VEHICLE_DEFS_BASE + 1,
                "vd1|3=jeep;vehicles/jeep2.vehicle.toml;5678abcd",
            ),
        ];
        assert!(matches!(
            decode_vehicle_def_configstrings(dup_names),
            Err(VehicleDefWireError::DuplicateName(ref n)) if n == "jeep"
        ));
    }
}
