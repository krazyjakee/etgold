//! Protocol 84 dynamic MTU wire-budget measurement and carry-forward snapshot entity assembly.

use std::collections::BTreeMap;

use etgold_net::{
    EntityState, FRAGMENT_SIZE, MsgWriter, ProtocolProfile, Snapshot, TrajectoryType,
    write_delta_entity,
};
use glam::Vec3;

use super::los::{QuantizedSoundOrigin, route_sound_origin_for_observer};

/// Default per-snapshot entity payload budget targeting a single non-fragmented UDP MTU packet.
pub const DEFAULT_SNAPSHOT_MTU_BUDGET: usize = 1200;

/// Default trailer reserve (bytes) left inside a single MTU payload for the `ENTITYNUM_NONE`
/// packet-entity terminator and `svc_EOF` opcode.
pub const DEFAULT_MTU_TRAILER_RESERVE: usize = 8;

/// Default maximum MTU payload limit targeting a single non-fragmented Netchan datagram.
pub const DEFAULT_MTU_PAYLOAD_LIMIT: usize = FRAGMENT_SIZE - 4;

/// Scratch buffer capacity (bytes) for measuring a single delta-encoded `EntityState`.
pub(super) const DELTA_MEASURE_BUFFER_BYTES: usize = 1024;

/// Final Protocol 84 `Snapshot.entities` payload assembled with carry-forward semantics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AssembledSnapshotEntities {
    /// Sorted ascending `EntityState` records ready to assign to `Snapshot::entities`:
    /// fresh updates merged with carried-forward `old_snap` records for still-relevant deferred
    /// entities (0-bit delta encoding; no entity blinking) and omitting non-relevant entities.
    pub entities: Vec<EntityState>,
    /// Sorted, deduplicated enemy entity numbers actually present in `entities`.
    pub visible_enemies: Vec<i32>,
    /// Sorted, deduplicated relevant entity numbers for this observer.
    pub relevant_entity_nums: Vec<i32>,
    /// Count of entities emitted with fresh state this tick.
    pub updated_count: usize,
    /// Count of still-relevant entities carried forward unchanged from `old_snap` (0 wire bits).
    pub carried_forward_count: usize,
    /// Count of previously present `old_snap` entities omitted so Protocol 84 sends `remove = 1`.
    pub removed_count: usize,
    /// Wire byte cost accounted for fresh updates + removals.
    pub wire_bytes_used: usize,
}

impl AssembledSnapshotEntities {
    /// Route a spatial sound origin from `source_entity_num`: exact when the source is relevant /
    /// visible to this observer, or coarsely quantized when out of sight.
    #[must_use]
    pub fn route_sound_origin(
        &self,
        source_entity_num: i32,
        raw_origin: Vec3,
    ) -> QuantizedSoundOrigin {
        route_sound_origin_for_observer(source_entity_num, raw_origin, &self.relevant_entity_nums)
    }
}

/// Exact Protocol 84 wire-budget context for dynamic MTU entity packing using live
/// [`MsgWriter::len()`] remaining capacity and [`write_delta_entity`] byte measurement.
pub struct DynamicMtuBudget<'a> {
    /// Client's acknowledged delta reference snapshot (`None` for full non-delta snapshots).
    pub old_snap: Option<&'a Snapshot>,
    /// Static map entity baselines used for newly appearing entities.
    pub baselines: &'a BTreeMap<u16, EntityState>,
    /// Negotiated protocol profile (`Et260b`, `EtLegacy`, or `EtGoldNative`).
    pub profile: ProtocolProfile,
    /// Exact remaining byte budget available for packet entities.
    pub remaining_bytes: usize,
    /// Maximum entity count allowed in the assembled snapshot (`256` for Classic clients,
    /// `usize::MAX` for Native clients).
    pub max_entities: usize,
}

/// Compute the exact remaining byte budget available for packet entities in `writer` before
/// reaching `mtu_payload_limit` (reserving `reserve_trailer_bytes` for the `ENTITYNUM_NONE`
/// sentinel and `svc_EOF` opcode).
#[must_use]
pub fn remaining_mtu_budget(
    writer: &MsgWriter,
    mtu_payload_limit: usize,
    reserve_trailer_bytes: usize,
) -> usize {
    mtu_payload_limit
        .saturating_sub(reserve_trailer_bytes)
        .saturating_sub(writer.len())
}

/// Longest a carried-forward player state keeps extrapolating (ms) before clients hold it.
///
/// Covers the slowest throttled player cadence (every 3 ticks at 20 Hz) plus one tick of MTU
/// budget deferral, bounding the visible correction when a distant player turns or stops.
pub const CARRY_EXTRAPOLATE_MS: i32 = 250;

/// Turn a player state about to be carried forward unchanged from a snapshot at `fresh_time_ms`
/// into a bounded `TR_LINEAR_STOP` extrapolation, so clients keep it moving at its last velocity
/// instead of freezing until its next throttled fresh update and then jumping.
///
/// `TR_INTERPOLATE` states start extrapolating at `fresh_time_ms`; `TR_LINEAR_STOP` states
/// (`g_smoothClients`, already timed by the game) only get their 50 ms window extended. Returns
/// `None` for stationary, non-finite or other trajectory types, and for states already converted,
/// so repeated carries stay byte-identical (0 delta bits).
#[must_use]
pub fn extrapolated_carry_state(state: &EntityState, fresh_time_ms: i32) -> Option<EntityState> {
    let pos = &state.pos;
    if !pos.tr_base.is_finite() || !pos.tr_delta.is_finite() || pos.tr_delta.length_squared() < 1.0
    {
        return None;
    }
    let mut out = *state;
    match pos.tr_type {
        TrajectoryType::Interpolate => out.pos.tr_time = fresh_time_ms,
        TrajectoryType::LinearStop if pos.tr_duration < CARRY_EXTRAPOLATE_MS => {}
        _ => return None,
    }
    out.pos.tr_type = TrajectoryType::LinearStop;
    out.pos.tr_type_raw = TrajectoryType::LinearStop.as_i32();
    out.pos.tr_duration = CARRY_EXTRAPOLATE_MS;
    Some(out)
}

/// Measure the exact Protocol 84 bitstream cost (in bits) of delta-encoding `new_state` relative
/// to `from_state` using a reusable scratch [`MsgWriter`].
///
/// Returns `None` if `new_state.number` is outside `0..profile.max_gentities()` or encoding fails.
#[must_use]
pub fn measure_delta_entity_bits(
    scratch: &mut MsgWriter,
    from_state: &EntityState,
    new_state: &EntityState,
    force: bool,
    profile: ProtocolProfile,
) -> Option<usize> {
    scratch.reset();
    write_delta_entity(scratch, from_state, Some(new_state), force, profile).ok()?;
    Some(scratch.bit_pos())
}

/// Merge fresh `updated_entities` (sorted ascending by `number`) with carried-forward `old_snap`
/// entities that remain in `relevant_entity_nums` (sorted ascending), capping at `max_entities`
/// while prioritizing fresh updates over carried-forward slots.
#[allow(clippy::too_many_arguments)]
pub(super) fn merge_carry_forward_entities(
    updated_entities: &[EntityState],
    relevant_entity_nums: &[i32],
    emitted_enemies: &[i32],
    deferred_enemies: &[i32],
    old_snap: Option<&Snapshot>,
    max_entities: usize,
    wire_bytes_used: usize,
    mut entities: Vec<EntityState>,
) -> AssembledSnapshotEntities {
    entities.clear();
    let fresh_limit = updated_entities.len().min(max_entities);
    let carry_budget = max_entities.saturating_sub(fresh_limit);

    let Some(old) = old_snap else {
        entities.extend_from_slice(&updated_entities[..fresh_limit]);
        let mut visible_enemies = Vec::with_capacity(emitted_enemies.len());
        for &enemy_num in emitted_enemies {
            if entities
                .binary_search_by_key(&enemy_num, |e| e.number)
                .is_ok()
            {
                visible_enemies.push(enemy_num);
            }
        }
        return AssembledSnapshotEntities {
            updated_count: entities.len(),
            entities,
            visible_enemies,
            relevant_entity_nums: Vec::new(),
            carried_forward_count: 0,
            removed_count: 0,
            wire_bytes_used,
        };
    };

    let old_sorted_buf: Vec<EntityState>;
    let old_ents: &[EntityState] = if old.entities.windows(2).all(|w| w[0].number < w[1].number) {
        &old.entities
    } else {
        let mut tmp = old.entities.clone();
        tmp.sort_by_key(|e| e.number);
        tmp.dedup_by_key(|e| e.number);
        old_sorted_buf = tmp;
        &old_sorted_buf
    };

    let fresh_slice = &updated_entities[..fresh_limit];
    let cap = fresh_slice
        .len()
        .saturating_add(carry_budget.min(old_ents.len()));
    if entities.capacity() < cap {
        entities.reserve(cap);
    }
    let mut visible_enemies = Vec::with_capacity(emitted_enemies.len() + deferred_enemies.len());

    let mut fresh_idx = 0usize;
    let mut old_idx = 0usize;
    let mut updated_count = 0usize;
    let mut carried_forward_count = 0usize;
    let mut removed_count = 0usize;

    while fresh_idx < fresh_slice.len() || old_idx < old_ents.len() {
        let fresh_num = fresh_slice.get(fresh_idx).map_or(i32::MAX, |e| e.number);
        let old_num = old_ents.get(old_idx).map_or(i32::MAX, |e| e.number);

        if fresh_num <= old_num {
            let state = fresh_slice[fresh_idx];
            entities.push(state);
            updated_count += 1;
            // Deferred enemies can appear here as re-timed extrapolated carries.
            if emitted_enemies.binary_search(&state.number).is_ok()
                || deferred_enemies.binary_search(&state.number).is_ok()
            {
                visible_enemies.push(state.number);
            }
            fresh_idx += 1;
            if fresh_num == old_num {
                old_idx += 1;
            }
        } else {
            let old_state = old_ents[old_idx];
            old_idx += 1;
            if relevant_entity_nums
                .binary_search(&old_state.number)
                .is_ok()
                && carried_forward_count < carry_budget
            {
                entities.push(old_state);
                carried_forward_count += 1;
                if deferred_enemies.binary_search(&old_state.number).is_ok()
                    || emitted_enemies.binary_search(&old_state.number).is_ok()
                {
                    visible_enemies.push(old_state.number);
                }
            } else {
                removed_count += 1;
            }
        }
    }

    visible_enemies.sort_unstable();
    visible_enemies.dedup();

    AssembledSnapshotEntities {
        entities,
        visible_enemies,
        relevant_entity_nums: Vec::new(),
        updated_count,
        carried_forward_count,
        removed_count,
        wire_bytes_used,
    }
}
