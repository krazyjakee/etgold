//! Protocol 84 dynamic MTU wire-budget measurement and carry-forward snapshot entity assembly.

use std::collections::BTreeMap;

use etgold_net::protocol::{ENTITY_RAW_FIELDS, ZERO_ENTITY_RAW_FIELDS, delta_entity_bit_len_raw};
use etgold_net::{
    EntityState, FRAGMENT_SIZE, MsgWriter, ProtocolProfile, Snapshot, TrajectoryType,
    delta_entity_bit_len,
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
#[derive(Debug, Clone, Default)]
pub struct AssembledSnapshotEntities {
    /// Sorted ascending `EntityState` records ready to assign to `Snapshot::entities`:
    /// fresh updates merged with carried-forward `old_snap` records for still-relevant deferred
    /// entities (0-bit delta encoding; no entity blinking) and omitting non-relevant entities.
    pub entities: Vec<EntityState>,
    /// Optional 1:1 parallel pre-marshaled `[u32; ENTITY_RAW_FIELDS]` array for `entities`
    /// populated by the live server's raw-field pipeline for zero-marshal `write_snapshot_with_raw`.
    pub(crate) entities_raw: Vec<[u32; ENTITY_RAW_FIELDS]>,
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

impl PartialEq for AssembledSnapshotEntities {
    fn eq(&self, other: &Self) -> bool {
        self.entities == other.entities
            && self.visible_enemies == other.visible_enemies
            && self.relevant_entity_nums == other.relevant_entity_nums
            && self.updated_count == other.updated_count
            && self.carried_forward_count == other.carried_forward_count
            && self.removed_count == other.removed_count
            && self.wire_bytes_used == other.wire_bytes_used
    }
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
/// to `from_state`.
///
/// Returns `None` if `new_state.number` is outside `0..profile.max_gentities()`.
#[must_use]
pub fn measure_delta_entity_bits(
    _scratch: &mut MsgWriter,
    from_state: &EntityState,
    new_state: &EntityState,
    force: bool,
    profile: ProtocolProfile,
) -> Option<usize> {
    delta_entity_bit_len(from_state, new_state, force, profile)
}

/// Measure the exact Protocol 84 bitstream cost (in bits) of delta-encoding `new_state` relative
/// to `from_state`, reusing pre-marshaled raw fields `to_raw` for `new_state` computed once per
/// tick across all observers.
#[inline]
#[must_use]
pub(super) fn measure_delta_entity_bits_with_to_raw(
    from_state: &EntityState,
    new_state: &EntityState,
    to_raw: &[u32; ENTITY_RAW_FIELDS],
    default_baseline: &EntityState,
    force: bool,
    profile: ProtocolProfile,
) -> Option<usize> {
    if from_state == new_state {
        return delta_entity_bit_len(from_state, new_state, force, profile);
    }
    if from_state.e_type == 0 && from_state == default_baseline {
        return delta_entity_bit_len_raw(
            &ZERO_ENTITY_RAW_FIELDS,
            to_raw,
            new_state.number,
            force,
            profile,
        );
    }
    let from_raw = from_state.raw_fields();
    delta_entity_bit_len_raw(&from_raw, to_raw, new_state.number, force, profile)
}

/// Advance monotonic `cursor` through ascending slice `sorted` and return whether `target` is
/// present.
#[inline]
fn advance_contains(sorted: &[i32], cursor: &mut usize, target: i32) -> bool {
    while *cursor < sorted.len() && sorted[*cursor] < target {
        *cursor += 1;
    }
    *cursor < sorted.len() && sorted[*cursor] == target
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
    entities: Vec<EntityState>,
) -> AssembledSnapshotEntities {
    merge_carry_forward_entities_into(
        updated_entities,
        relevant_entity_nums,
        emitted_enemies,
        deferred_enemies,
        old_snap,
        max_entities,
        wire_bytes_used,
        entities,
        Vec::new(),
    )
}

/// Variant of [`merge_carry_forward_entities`] that also reuses a caller-supplied
/// `visible_enemies` buffer and replaces per-entity binary searches with single-pass `O(R + E)`
/// monotonic merge pointers.
#[allow(clippy::too_many_arguments)]
pub(super) fn merge_carry_forward_entities_into(
    updated_entities: &[EntityState],
    relevant_entity_nums: &[i32],
    emitted_enemies: &[i32],
    deferred_enemies: &[i32],
    old_snap: Option<&Snapshot>,
    max_entities: usize,
    wire_bytes_used: usize,
    mut entities: Vec<EntityState>,
    mut visible_enemies: Vec<i32>,
) -> AssembledSnapshotEntities {
    entities.clear();
    visible_enemies.clear();
    let fresh_limit = updated_entities.len().min(max_entities);
    let carry_budget = max_entities.saturating_sub(fresh_limit);

    let Some(old) = old_snap else {
        entities.extend_from_slice(&updated_entities[..fresh_limit]);
        visible_enemies.reserve(emitted_enemies.len());
        let mut ent_idx = 0usize;
        for &enemy_num in emitted_enemies {
            while ent_idx < entities.len() && entities[ent_idx].number < enemy_num {
                ent_idx += 1;
            }
            if ent_idx < entities.len() && entities[ent_idx].number == enemy_num {
                visible_enemies.push(enemy_num);
            }
        }
        return AssembledSnapshotEntities {
            updated_count: entities.len(),
            entities,
            entities_raw: Vec::new(),
            visible_enemies,
            relevant_entity_nums: Vec::new(),
            carried_forward_count: 0,
            removed_count: 0,
            wire_bytes_used,
        };
    };

    let old_ents: &[EntityState] = &old.entities;
    debug_assert!(old_ents.windows(2).all(|w| w[0].number < w[1].number));

    let fresh_slice = &updated_entities[..fresh_limit];
    let cap = fresh_slice
        .len()
        .saturating_add(carry_budget.min(old_ents.len()));
    if entities.capacity() < cap {
        entities.reserve(cap);
    }
    let enemy_cap = emitted_enemies.len() + deferred_enemies.len();
    if visible_enemies.capacity() < enemy_cap {
        visible_enemies.reserve(enemy_cap);
    }

    let mut fresh_idx = 0usize;
    let mut old_idx = 0usize;
    let mut rel_idx = 0usize;
    let mut emitted_idx = 0usize;
    let mut deferred_idx = 0usize;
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
            if advance_contains(emitted_enemies, &mut emitted_idx, state.number)
                || advance_contains(deferred_enemies, &mut deferred_idx, state.number)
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
            if advance_contains(relevant_entity_nums, &mut rel_idx, old_state.number)
                && carried_forward_count < carry_budget
            {
                entities.push(old_state);
                carried_forward_count += 1;
                if advance_contains(deferred_enemies, &mut deferred_idx, old_state.number)
                    || advance_contains(emitted_enemies, &mut emitted_idx, old_state.number)
                {
                    visible_enemies.push(old_state.number);
                }
            } else {
                removed_count += 1;
            }
        }
    }

    debug_assert!(visible_enemies.windows(2).all(|w| w[0] < w[1]));

    AssembledSnapshotEntities {
        entities,
        entities_raw: Vec::new(),
        visible_enemies,
        relevant_entity_nums: Vec::new(),
        updated_count,
        carried_forward_count,
        removed_count,
        wire_bytes_used,
    }
}

/// Variant of [`merge_carry_forward_entities_into`] that consumes an index-sorted `updated_order`
/// `(entity_num, slot)` over `updated_entities` + `updated_raws` and simultaneously populates
/// `entities_raw` alongside `entities` with zero `EntityState::raw_fields()` calls for fresh and
/// carried-forward entities.
#[allow(clippy::too_many_arguments)]
pub(super) fn merge_carry_forward_entities_with_raw_into(
    updated_order: &[(i32, u32)],
    updated_entities: &[EntityState],
    updated_raws: &[[u32; ENTITY_RAW_FIELDS]],
    relevant_entity_nums: &[i32],
    emitted_enemies: &[i32],
    deferred_enemies: &[i32],
    old_snap: Option<&Snapshot>,
    old_raw: Option<&[[u32; ENTITY_RAW_FIELDS]]>,
    max_entities: usize,
    wire_bytes_used: usize,
    mut entities: Vec<EntityState>,
    mut entities_raw: Vec<[u32; ENTITY_RAW_FIELDS]>,
    mut visible_enemies: Vec<i32>,
) -> AssembledSnapshotEntities {
    entities.clear();
    entities_raw.clear();
    visible_enemies.clear();
    let fresh_limit = updated_order.len().min(max_entities);
    let carry_budget = max_entities.saturating_sub(fresh_limit);

    let Some(old) = old_snap else {
        entities.reserve(fresh_limit);
        entities_raw.reserve(fresh_limit);
        for &(_, slot) in &updated_order[..fresh_limit] {
            let s = slot as usize;
            entities.push(updated_entities[s]);
            entities_raw.push(updated_raws[s]);
        }
        visible_enemies.reserve(emitted_enemies.len());
        let mut ent_idx = 0usize;
        for &enemy_num in emitted_enemies {
            while ent_idx < entities.len() && entities[ent_idx].number < enemy_num {
                ent_idx += 1;
            }
            if ent_idx < entities.len() && entities[ent_idx].number == enemy_num {
                visible_enemies.push(enemy_num);
            }
        }
        return AssembledSnapshotEntities {
            updated_count: entities.len(),
            entities,
            entities_raw,
            visible_enemies,
            relevant_entity_nums: Vec::new(),
            carried_forward_count: 0,
            removed_count: 0,
            wire_bytes_used,
        };
    };

    let old_ents: &[EntityState] = &old.entities;
    debug_assert!(old_ents.windows(2).all(|w| w[0].number < w[1].number));
    let old_raw_valid = old_raw.filter(|r| r.len() == old_ents.len());

    let fresh_slice = &updated_order[..fresh_limit];
    let cap = fresh_slice
        .len()
        .saturating_add(carry_budget.min(old_ents.len()));
    if entities.capacity() < cap {
        entities.reserve(cap);
    }
    if entities_raw.capacity() < cap {
        entities_raw.reserve(cap);
    }
    let enemy_cap = emitted_enemies.len() + deferred_enemies.len();
    if visible_enemies.capacity() < enemy_cap {
        visible_enemies.reserve(enemy_cap);
    }

    let mut fresh_idx = 0usize;
    let mut old_idx = 0usize;
    let mut rel_idx = 0usize;
    let mut emitted_idx = 0usize;
    let mut deferred_idx = 0usize;
    let mut updated_count = 0usize;
    let mut carried_forward_count = 0usize;
    let mut removed_count = 0usize;

    while fresh_idx < fresh_slice.len() || old_idx < old_ents.len() {
        let fresh_num = fresh_slice.get(fresh_idx).map_or(i32::MAX, |&(n, _)| n);
        let old_num = old_ents.get(old_idx).map_or(i32::MAX, |e| e.number);

        if fresh_num <= old_num {
            let slot = fresh_slice[fresh_idx].1 as usize;
            let state = updated_entities[slot];
            entities.push(state);
            entities_raw.push(updated_raws[slot]);
            updated_count += 1;
            if advance_contains(emitted_enemies, &mut emitted_idx, state.number)
                || advance_contains(deferred_enemies, &mut deferred_idx, state.number)
            {
                visible_enemies.push(state.number);
            }
            fresh_idx += 1;
            if fresh_num == old_num {
                old_idx += 1;
            }
        } else {
            let old_state = old_ents[old_idx];
            let carry_raw = old_raw_valid.map(|r| r[old_idx]);
            old_idx += 1;
            if advance_contains(relevant_entity_nums, &mut rel_idx, old_state.number)
                && carried_forward_count < carry_budget
            {
                entities.push(old_state);
                entities_raw.push(carry_raw.unwrap_or_else(|| old_state.raw_fields()));
                carried_forward_count += 1;
                if advance_contains(deferred_enemies, &mut deferred_idx, old_state.number)
                    || advance_contains(emitted_enemies, &mut emitted_idx, old_state.number)
                {
                    visible_enemies.push(old_state.number);
                }
            } else {
                removed_count += 1;
            }
        }
    }

    debug_assert!(visible_enemies.windows(2).all(|w| w[0] < w[1]));

    AssembledSnapshotEntities {
        entities,
        entities_raw,
        visible_enemies,
        relevant_entity_nums: Vec::new(),
        updated_count,
        carried_forward_count,
        removed_count,
        wire_bytes_used,
    }
}
