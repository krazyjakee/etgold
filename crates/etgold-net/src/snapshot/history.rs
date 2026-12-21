use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use super::parse::parse_packet_entities_with_into;
use crate::error::NetError;
use crate::msg::MsgReader;
use crate::protocol::{
    EntityState, MAX_GENTITIES, MAX_MAP_AREA_BYTES, NATIVE_MAX_GENTITIES, PACKET_BACKUP,
    PACKET_MASK, PlayerState, ProtocolProfile, read_delta_playerstate,
};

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
    recycled_entities: Option<Vec<EntityState>>,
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
            recycled_entities: None,
        }
    }

    /// Clear all stored snapshots and entity baselines.
    pub fn clear(&mut self) {
        self.snapshots.fill(None);
        self.baselines = default_baselines();
        self.latest_message_num = 0;
        self.recycled_entities = None;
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

    /// Replace entity baselines (typically called when a new [`super::Gamestate`] arrives).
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

    fn recycle_evicted(&mut self, evicted: Option<Arc<Snapshot>>) {
        let Some(mut arc) = evicted else {
            return;
        };
        if let Some(snap) = Arc::get_mut(&mut arc) {
            let mut buf = std::mem::take(&mut snap.entities);
            buf.clear();
            let keep = self
                .recycled_entities
                .as_ref()
                .is_none_or(|cur| buf.capacity() > cur.capacity());
            if keep {
                self.recycled_entities = Some(buf);
            }
        }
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
                let evicted = self.snapshots[idx].take();
                self.recycle_evicted(evicted);
            }
            old_msg += 1;
        }
        let msg_num = snap.message_num;
        let evicted = self.snapshots[(msg_num as usize) & PACKET_MASK].replace(snap);
        self.recycle_evicted(evicted);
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

        let mut entities = self.recycled_entities.take().unwrap_or_default();
        let (valid, area_mask, player_state) = {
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

            parse_packet_entities_with_into(
                reader,
                old_snap.map(|s| s.entities.as_slice()),
                |num| self.baselines.get(num as usize),
                profile,
                &mut entities,
            )?;

            (valid, area_mask, player_state)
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

    /// Parse an `svc_snapshot` body from `reader` directly into `out`, reusing `out.entities`'s
    /// allocation (`CL_ParseSnapshot` + `CL_ParsePacketEntities`).
    pub fn parse_snapshot_into(
        &mut self,
        reader: &mut MsgReader<'_>,
        message_num: i32,
        server_command_num: i32,
        profile: ProtocolProfile,
        out: &mut Snapshot,
    ) -> Result<(), NetError> {
        let server_time = reader.read_long()?;
        let delta_byte = i32::from(reader.read_byte()?);
        let delta_num = if delta_byte == 0 {
            -1
        } else {
            message_num.saturating_sub(delta_byte)
        };
        let snap_flags = reader.read_byte()?;

        let (valid, player_state) = {
            let (old_snap, valid) = if delta_num <= 0 {
                (None, true)
            } else {
                match self.get(delta_num) {
                    Some(prev) => (Some(prev), true),
                    None => (None, false),
                }
            };

            let area_len = usize::from(reader.read_byte()?);
            out.area_mask.read_from(reader, area_len)?;

            let player_state =
                read_delta_playerstate(reader, old_snap.map(|s| &s.player_state), profile)?;

            parse_packet_entities_with_into(
                reader,
                old_snap.map(|s| s.entities.as_slice()),
                |num| self.baselines.get(num as usize),
                profile,
                &mut out.entities,
            )?;

            (valid, player_state)
        };

        out.server_time = server_time;
        out.message_num = message_num;
        out.delta_num = delta_num;
        out.snap_flags = snap_flags;
        out.player_state = player_state;
        out.server_command_num = server_command_num;
        out.valid = valid;

        if out.valid {
            self.record(out.clone());
        }

        Ok(())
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
