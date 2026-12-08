//! Territory- and objective-gated `vehicle_spawn` pads (Iron Valley overhaul, S1).
//!
//! A pad is *gated* when its entity carries any of:
//! - `team "owner"` + `region_id`: the pad belongs to whoever owns the territory region. A
//!   neutral region spawns nothing. When ownership changes, an unoccupied vehicle from the pad is
//!   despawned at once and the pad respawns for the new owner after `respawn_time`. A vehicle
//!   that was crewed at the moment of the change stays with its crew; it is despawned once it has
//!   been left empty for [`ORPHAN_ABANDON_MS`].
//! - `region_id`: a region disabled by the small-population layout (`min_players`) disables
//!   the pad for the round.
//! - `objective_id`: the pad only (re)spawns while `MapObjectives::is_operational(id)` (a
//!   `vehicle_depot` objective). Vehicles already on the field are not removed when the
//!   objective goes down.
//!
//! Region ownership is read from the territory configstrings (the same records clients decode),
//! so the host needs no extra bridge plumbing. Ungated pads keep the classic behaviour.

use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::objectives::MapObjectives;
use crate::territory::{TerritoryWireRegion, decode_wire_regions};

use super::defs::legacy_vehicle_type_for_spec;
use super::{NativeVehicleGameHost, VehicleSpawnDef};

/// How often (ms) the pad sync re-decodes the territory region configstrings.
const PAD_REGION_REFRESH_MS: i32 = 200;

/// Grace (ms) after map start before `team "owner"` pads on a map without any territory data
/// fall back to spawning a neutral vehicle (non-territory gametypes on a territory map).
const NO_TERRITORY_FALLBACK_MS: i32 = 3_000;

/// An orphaned vehicle (its pad changed owner while it was crewed) left empty this long (ms) is
/// despawned so the pad can respawn for the new owner.
pub(super) const ORPHAN_ABANDON_MS: i32 = 30_000;

/// Wire region ids are sanitized to 32 chars (`encode_region_record`).
const WIRE_REGION_ID_CHARS: usize = 32;

/// Per-map pad-sync state owned by [`NativeVehicleGameHost`].
#[derive(Debug, Default)]
pub(crate) struct VehiclePadSync {
    /// Latest decoded territory regions (empty when the map has no territory engine).
    regions: Vec<TerritoryWireRegion>,
    /// Next server time at which [`Self::regions`] is refreshed.
    next_refresh_ms: i32,
    /// Server time after which a map without territory data uses the neutral fallback.
    fallback_after_ms: i32,
}

impl VehiclePadSync {
    /// Reset for a new map / round starting at `level_time`.
    pub(super) fn reset(&mut self, level_time: i32) {
        self.regions.clear();
        self.next_refresh_ms = 0;
        self.fallback_after_ms = level_time.saturating_add(NO_TERRITORY_FALLBACK_MS);
    }

    fn region(&self, id: &str) -> Option<&TerritoryWireRegion> {
        let wire_id: String = id.chars().take(WIRE_REGION_ID_CHARS).collect();
        self.regions
            .iter()
            .find(|r| r.id.eq_ignore_ascii_case(&wire_id))
    }

    /// Team the pad currently spawns for, or `None` when the pad is disabled (inactive region,
    /// neutral owner region/flag, unknown region/flag, or ownership not known yet).
    fn pad_team(
        &self,
        spawn: &VehicleSpawnDef,
        objectives: &MapObjectives,
        level_time: i32,
    ) -> Option<EntityTeam> {
        if let Some(flag_id) = spawn.flag_id.as_deref() {
            let owner = objectives.capture_flag_owner(flag_id)?;
            if spawn.team_owner {
                return (owner != EntityTeam::Neutral).then_some(owner);
            }
            return (owner == spawn.team).then_some(spawn.team);
        }
        let region = spawn.region_id.as_deref().and_then(|id| self.region(id));
        if region.is_some_and(|r| !r.active) {
            return None;
        }
        if !spawn.team_owner {
            return Some(spawn.team);
        }
        if self.regions.is_empty() {
            // No territory data (yet): wait briefly for the territory engine, then treat the
            // pad as a classic neutral pad so non-territory gametypes still get vehicles.
            return (level_time >= self.fallback_after_ms && spawn.region_id.is_some())
                .then_some(EntityTeam::Neutral);
        }
        region
            .map(|r| r.owner)
            .filter(|&owner| owner != EntityTeam::Neutral)
    }
}

impl NativeVehicleGameHost {
    /// Team a destroyed / dormant vehicle at `idx` may respawn as right now, or `None` while its
    /// pad is disabled or its `objective_id` is not operational.
    pub(super) fn pad_respawn_team(&self, idx: usize, level_time: i32) -> Option<EntityTeam> {
        let spawn = &self.vehicles.get(idx)?.spawn;
        if !spawn.is_gated() {
            return Some(spawn.team);
        }
        if !spawn.objectives_allow(&self.objectives) {
            return None;
        }
        self.vehicle_pads
            .pad_team(spawn, &self.objectives, level_time)
    }

    /// Switch vehicle `idx` to its pad's definition for `team` (#172: `vehicle_role` /
    /// `vehicle_type_<team>` pads spawn the owning team's own vehicle) before it (re)spawns.
    /// No-op when the definition is unchanged or has no runtime spec.
    fn apply_pad_team_definition(&mut self, idx: usize, team: EntityTeam) {
        let Some(v) = self.vehicles.get(idx) else {
            return;
        };
        let def_id = v.spawn.team_defs.for_team(team);
        if def_id == v.def_id {
            return;
        }
        let Some(spec) = self.vehicle_defs.spec_arc(def_id) else {
            tracing::debug!(
                entity = v.entity_num,
                def_id = def_id.0,
                "missing runtime spec for pad team vehicle; keeping current definition"
            );
            return;
        };
        let v = &mut self.vehicles[idx];
        tracing::debug!(
            entity = v.entity_num,
            from = %v.spec.name,
            to = %spec.name,
            ?team,
            "vehicle pad switched to the owning team's vehicle"
        );
        v.spawn.vehicle_type = legacy_vehicle_type_for_spec(&spec);
        v.spawn.vehicle_type_name.clone_from(&spec.name);
        v.def_id = def_id;
        v.spec = spec;
    }

    /// Per-frame pad upkeep: refresh territory ownership, despawn vehicles whose `team "owner"`
    /// pad changed hands, and reschedule their respawn (see module docs).
    pub(super) fn sync_vehicle_pads(&mut self, level_time: i32, engine: &mut dyn GameEngineBridge) {
        if !self.vehicles.iter().any(|v| v.spawn.is_gated()) {
            return;
        }
        if level_time >= self.vehicle_pads.next_refresh_ms {
            let mut regions = std::mem::take(&mut self.vehicle_pads.regions);
            decode_wire_regions(|idx| engine.get_configstring(idx), &mut regions);
            self.vehicle_pads.regions = regions;
            self.vehicle_pads.next_refresh_ms = level_time.saturating_add(PAD_REGION_REFRESH_MS);
        }

        for idx in 0..self.vehicles.len() {
            if !self.vehicles[idx].spawn.is_gated() {
                continue;
            }
            if self.vehicles[idx].has_any_occupant() {
                self.vehicles[idx].last_occupied_ms = level_time;
            }
            // A dormant pad (absent from snapshots) or a wreck due to respawn this frame takes
            // the current owner's definition before `run_frame` respawns it (#172).
            let v = &self.vehicles[idx];
            let respawn_due = v.dormant
                || (v.is_destroyed() && v.respawn_at_ms > 0 && level_time >= v.respawn_at_ms);
            if respawn_due && let Some(team) = self.pad_respawn_team(idx, level_time) {
                self.apply_pad_team_definition(idx, team);
            }
            if !self.vehicles[idx].spawn.team_owner {
                continue;
            }
            // Ownership is unknown until the territory configstrings arrive (or the fallback),
            // except for `flag_id`-controlled pads which read live capture-flag ownership directly.
            if self.vehicles[idx].spawn.flag_id.is_none()
                && self.vehicle_pads.regions.is_empty()
                && level_time < self.vehicle_pads.fallback_after_ms
            {
                continue;
            }
            let owner = self
                .vehicle_pads
                .pad_team(&self.vehicles[idx].spawn, &self.objectives, level_time)
                .unwrap_or(EntityTeam::Neutral);
            let respawn_ms = self.vehicles[idx].spawn.respawn_ms.max(0);
            let respawn_at = level_time.saturating_add(respawn_ms).max(1);
            let previous = self.vehicles[idx].pad_owner.replace(owner);
            let intact = self.vehicles[idx].is_present() && !self.vehicles[idx].is_destroyed();
            let occupied = self.vehicles[idx].has_any_occupant();

            if let Some(previous) = previous
                && previous != owner
            {
                if intact && !occupied {
                    self.despawn_vehicle_to_pad(idx, respawn_at, engine);
                } else if !intact {
                    self.vehicles[idx].respawn_at_ms = respawn_at;
                }
                // Crewed vehicles stay with their crew (orphaned) until abandoned or destroyed.
                tracing::debug!(
                    entity = self.vehicles[idx].entity_num,
                    ?previous,
                    ?owner,
                    "vehicle pad changed owner"
                );
                continue;
            }

            // Orphan abandonment: an intact vehicle whose team no longer matches the pad owner.
            if intact
                && !occupied
                && self.vehicles[idx].team != owner
                && level_time.saturating_sub(self.vehicles[idx].last_occupied_ms)
                    >= ORPHAN_ABANDON_MS
            {
                self.despawn_vehicle_to_pad(idx, respawn_at, engine);
            }
        }
    }

    /// Remove vehicle `idx` from the world (unlinked, no snapshot) until `respawn_at_ms`.
    pub(super) fn despawn_vehicle_to_pad(
        &mut self,
        idx: usize,
        respawn_at_ms: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let Some(v) = self.vehicles.get_mut(idx) else {
            return;
        };
        let ent = v.entity_num;
        v.make_dormant(respawn_at_ms);
        engine.unlink_entity(ent);
    }
}
