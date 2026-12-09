//! Carryable, dropoff-zone, stage-gating, and win-objective runtime operations on
//! [`super::MapObjectives`].

use glam::Vec3;

use super::MapObjectives;
use super::carryables::{
    Carryable, CarryableState, CarryableTouchResult, DROP_REPICKUP_COOLDOWN_MS, DeliveryResult,
    DropoffZone,
};
use super::types::{ObjectiveEvent, ObjectiveKind, ObjectiveState, ObjectiveTeamRule};
use crate::interest::EntityTeam;

impl MapObjectives {
    /// `true` when the map has any `egw_carryable` entities.
    #[must_use]
    pub fn has_carryables(&self) -> bool {
        !self.carryables.is_empty()
    }

    /// `true` when the map has any `egw_objective`, `egw_carryable`, `egw_dropoff_zone`, or
    /// `egw_capture_flag` entities (drives `CS_OID_*` publication).
    #[must_use]
    pub fn has_objectives_or_carryables(&self) -> bool {
        !self.objectives.is_empty()
            || !self.carryables.is_empty()
            || !self.dropoff_zones.is_empty()
            || !self.capture_flags.is_empty()
    }

    /// All carryables.
    #[must_use]
    pub fn carryables(&self) -> &[Carryable] {
        &self.carryables
    }

    /// All dropoff zones.
    #[must_use]
    pub fn dropoff_zones(&self) -> &[DropoffZone] {
        &self.dropoff_zones
    }

    /// Resolve `model "*N"` inline brush bounds on `egw_dropoff_zone` entities from the collision
    /// world during map initialization.
    pub fn resolve_dropoff_inline_bounds(
        &mut self,
        mut get_bounds: impl FnMut(usize) -> Option<(Vec3, Vec3)>,
    ) {
        for zone in &mut self.dropoff_zones {
            let Some(model) = zone.def.inline_model else {
                continue;
            };
            if let Some((a, b)) = get_bounds(model)
                && a.is_finite()
                && b.is_finite()
            {
                let (lo, hi) = (a.min(b), a.max(b));
                zone.def.bounds = Some((lo, hi));
                if zone.def.origin == Vec3::ZERO {
                    zone.def.origin = (lo + hi) * 0.5;
                }
            }
        }
    }

    /// `true` when `objective_id` is complete:
    /// - `egw_objective`: `Destroyed` for a `destructible`, `Built` for a `constructible`;
    /// - `egw_dropoff_zone`: `delivered >= required_count`;
    /// - `egw_carryable`: permanently captured.
    ///
    /// Unknown IDs return `false` (fail-closed for stage gating and win conditions).
    #[must_use]
    pub fn is_objective_complete(&self, objective_id: &str) -> bool {
        if let Some(&idx) = self.by_id.get(objective_id)
            && let Some(o) = self.objectives.get(idx)
        {
            return match o.def.kind {
                ObjectiveKind::Destructible => o.state == ObjectiveState::Destroyed,
                ObjectiveKind::Constructible => o.state == ObjectiveState::Built,
            };
        }
        if let Some(&idx) = self.dropoff_by_id.get(objective_id)
            && let Some(zone) = self.dropoff_zones.get(idx)
        {
            return zone.is_complete();
        }
        if let Some(&idx) = self.carryable_by_id.get(objective_id)
            && let Some(c) = self.carryables.get(idx)
        {
            return c.is_captured();
        }
        false
    }

    /// `true` when every id in `required` is currently complete (empty slice is always satisfied).
    #[must_use]
    pub fn are_objectives_complete(&self, required: &[String]) -> bool {
        required.iter().all(|id| self.is_objective_complete(id))
    }

    /// `true` when `egw_objective` `index` has all of its `requires_objectives` satisfied.
    #[must_use]
    pub fn objective_unlocked(&self, index: usize) -> bool {
        self.objectives
            .get(index)
            .is_some_and(|o| self.are_objectives_complete(&o.def.requires_objectives))
    }

    /// `true` when `egw_carryable` `index` has all of its `requires_objectives` satisfied.
    #[must_use]
    pub fn carryable_unlocked(&self, index: usize) -> bool {
        self.carryables
            .get(index)
            .is_some_and(|c| self.are_objectives_complete(&c.def.requires_objectives))
    }

    /// `true` when `egw_dropoff_zone` `index` has all of its `requires_objectives` satisfied.
    #[must_use]
    pub fn dropoff_unlocked(&self, index: usize) -> bool {
        self.dropoff_zones
            .get(index)
            .is_some_and(|z| self.are_objectives_complete(&z.def.requires_objectives))
    }

    /// Evaluate `worldspawn.egw_win_objectives` across `egw_objective`, `egw_dropoff_zone`, and
    /// `egw_carryable` entities. Returns the winning attacking team once every listed objective is
    /// complete and all attackers agree (`None` otherwise).
    #[must_use]
    pub fn win_objective_winner(
        &self,
        win_objectives: &[String],
        defending: Option<EntityTeam>,
    ) -> Option<EntityTeam> {
        if win_objectives.is_empty() {
            return None;
        }
        let enemy_of = |t: EntityTeam| match t {
            EntityTeam::Axis => EntityTeam::Allies,
            EntityTeam::Allies => EntityTeam::Axis,
            EntityTeam::Neutral => EntityTeam::Neutral,
        };
        let mut winner: Option<EntityTeam> = None;
        for id in win_objectives {
            if !self.is_objective_complete(id) {
                return None;
            }
            let attacker = if let Some(def) = defending {
                enemy_of(def)
            } else if let Some(&idx) = self.by_id.get(id) {
                let o = self.objectives.get(idx)?;
                match (o.def.kind, o.def.team) {
                    (ObjectiveKind::Constructible, _) => o.built_for,
                    (ObjectiveKind::Destructible, ObjectiveTeamRule::Fixed(owner)) => {
                        enemy_of(owner)
                    }
                    (ObjectiveKind::Destructible, ObjectiveTeamRule::RegionOwner) => {
                        EntityTeam::Neutral
                    }
                }
            } else if let Some(&idx) = self.dropoff_by_id.get(id) {
                let zone = self.dropoff_zones.get(idx)?;
                zone.completed_by
                    .or(zone.def.team)
                    .unwrap_or(EntityTeam::Neutral)
            } else if let Some(&idx) = self.carryable_by_id.get(id) {
                let c = self.carryables.get(idx)?;
                c.captured_by.or(c.def.team).unwrap_or(EntityTeam::Neutral)
            } else {
                return None;
            };
            if attacker == EntityTeam::Neutral || winner.is_some_and(|w| w != attacker) {
                return None;
            }
            winner = Some(attacker);
        }
        winner
    }

    /// Index of the carryable currently carried by `client_num`, if any.
    #[must_use]
    pub fn carried_by(&self, client_num: i32) -> Option<usize> {
        self.carryables.iter().position(|c| {
            matches!(
                c.state,
                CarryableState::Carried {
                    client_num: cid,
                    ..
                } if cid == client_num
            )
        })
    }

    /// Record the latest world position of `client_num` on the carryable they hold.
    pub fn update_carrier_position(&mut self, client_num: i32, origin: Vec3) {
        if !origin.is_finite() {
            return;
        }
        if let Some(idx) = self.carried_by(client_num) {
            self.carryables[idx].last_carrier_pos = origin;
        }
    }

    /// Drop carryable `index` at `drop_origin` (if currently carried).
    pub fn drop_carryable(
        &mut self,
        index: usize,
        drop_origin: Vec3,
        now_ms: i32,
        voluntary_dropper: Option<i32>,
    ) -> bool {
        let Some(c) = self.carryables.get_mut(index) else {
            return false;
        };
        let CarryableState::Carried { client_num, team } = c.state else {
            return false;
        };
        let origin = if drop_origin.is_finite() {
            drop_origin
        } else {
            c.def.origin
        };
        c.state = CarryableState::Dropped {
            origin,
            dropped_at_ms: now_ms,
            dropper: voluntary_dropper,
        };
        c.last_carrier_pos = origin;
        self.events.push(ObjectiveEvent::CarryableDropped {
            index,
            client_num,
            team,
            origin,
        });
        true
    }

    /// Drop whatever carryable `client_num` is holding (if any), returning its index.
    pub fn drop_carried_by(
        &mut self,
        client_num: i32,
        drop_origin: Option<Vec3>,
        now_ms: i32,
        voluntary: bool,
    ) -> Option<usize> {
        let idx = self.carried_by(client_num)?;
        let origin = drop_origin.unwrap_or(self.carryables[idx].last_carrier_pos);
        let dropper = voluntary.then_some(client_num);
        self.drop_carryable(idx, origin, now_ms, dropper)
            .then_some(idx)
    }

    /// Return any dropped carryables whose `return_time_ms` timeout has elapsed.
    pub fn tick_carryable_timeouts(&mut self, now_ms: i32) -> Vec<usize> {
        let mut returned = Vec::new();
        for index in 0..self.carryables.len() {
            let expired = matches!(
                self.carryables[index].state,
                CarryableState::Dropped { dropped_at_ms, .. }
                    if self.carryables[index].def.return_time_ms > 0
                        && now_ms.saturating_sub(dropped_at_ms)
                            >= self.carryables[index].def.return_time_ms
            );
            if expired {
                let home = self.carryables[index].def.origin;
                self.carryables[index].state = CarryableState::AtHome;
                self.carryables[index].last_carrier_pos = home;
                self.events.push(ObjectiveEvent::CarryableReturned {
                    index,
                    by_defender: false,
                    defender_team: None,
                });
                returned.push(index);
            }
        }
        returned
    }

    /// Evaluate a living, non-carrying player `client_num` (`team`) at `pos` touching any
    /// unlocked `AtHome` / `Dropped` carryable (either picking it up or returning it as a
    /// defender).
    pub fn try_touch_carryable(
        &mut self,
        client_num: i32,
        team: EntityTeam,
        pos: Vec3,
        now_ms: i32,
    ) -> Option<CarryableTouchResult> {
        if !pos.is_finite() || team == EntityTeam::Neutral || self.carried_by(client_num).is_some()
        {
            return None;
        }
        for index in 0..self.carryables.len() {
            if !self.carryable_unlocked(index) {
                continue;
            }
            let (item_pos, from_home, blocked_by_cooldown) = match self.carryables[index].state {
                CarryableState::AtHome => (self.carryables[index].def.origin, true, false),
                CarryableState::Dropped {
                    origin,
                    dropped_at_ms,
                    dropper,
                } => {
                    let cooled = dropper == Some(client_num)
                        && now_ms.saturating_sub(dropped_at_ms) < DROP_REPICKUP_COOLDOWN_MS;
                    (origin, false, cooled)
                }
                CarryableState::Carried { .. } | CarryableState::Captured => continue,
            };
            let r = self.carryables[index].def.radius;
            if pos.distance_squared(item_pos) > r * r {
                continue;
            }
            if !blocked_by_cooldown && self.carryables[index].def.can_pickup(team) {
                let powerup_slot = self.carryables[index].def.wire_powerup_slot();
                let item_index = self.carryables[index].def.wire_item_index();
                self.carryables[index].state = CarryableState::Carried { client_num, team };
                self.carryables[index].last_carrier_pos = pos;
                self.events.push(ObjectiveEvent::CarryablePickedUp {
                    index,
                    client_num,
                    team,
                    from_home,
                });
                return Some(CarryableTouchResult::PickedUp {
                    index,
                    powerup_slot,
                    item_index,
                });
            }
            if !from_home
                && self.carryables[index].def.defender_return
                && self.carryables[index].def.is_defender(team)
            {
                let home = self.carryables[index].def.origin;
                self.carryables[index].state = CarryableState::AtHome;
                self.carryables[index].last_carrier_pos = home;
                self.events.push(ObjectiveEvent::CarryableReturned {
                    index,
                    by_defender: true,
                    defender_team: Some(team),
                });
                return Some(CarryableTouchResult::Returned { index });
            }
        }
        None
    }

    /// Evaluate a carrier `client_num` (`team`) at `pos` delivering their carried item into any
    /// matching unlocked `egw_dropoff_zone`.
    pub fn try_deliver_carryable(
        &mut self,
        client_num: i32,
        team: EntityTeam,
        pos: Vec3,
    ) -> Option<DeliveryResult> {
        let carryable_index = self.carried_by(client_num)?;
        let zone_index = (0..self.dropoff_zones.len()).find(|&z_idx| {
            self.dropoff_unlocked(z_idx)
                && self.dropoff_zones[z_idx].accepts(&self.carryables[carryable_index].def, team)
                && self.dropoff_zones[z_idx].contains(pos)
        })?;

        self.dropoff_zones[zone_index].delivered =
            self.dropoff_zones[zone_index].delivered.saturating_add(1);
        let delivered = self.dropoff_zones[zone_index].delivered;
        let required = self.dropoff_zones[zone_index].def.required_count;
        let zone_completed = delivered >= required;
        if zone_completed {
            self.dropoff_zones[zone_index].completed_by = Some(team);
            self.effects_dirty = true;
        }

        let respawn_needed = self.carryables[carryable_index].def.respawn_on_capture
            && self.dropoff_zones.iter().any(|z| {
                !z.is_complete()
                    && (self.carryables[carryable_index].def.carryable_id == z.def.carryable_id
                        || self.carryables[carryable_index].def.id == z.def.carryable_id)
            });
        let home = self.carryables[carryable_index].def.origin;
        self.carryables[carryable_index].captured_by = Some(team);
        self.carryables[carryable_index].last_carrier_pos = home;
        self.carryables[carryable_index].state = if respawn_needed {
            CarryableState::AtHome
        } else {
            CarryableState::Captured
        };

        self.events.push(ObjectiveEvent::CarryableCaptured {
            carryable_index,
            zone_index,
            client_num,
            team,
            delivered,
            required,
        });
        if zone_completed {
            self.events
                .push(ObjectiveEvent::DropoffCompleted { zone_index, team });
        }

        Some(DeliveryResult {
            carryable_index,
            zone_index,
            zone_completed,
        })
    }
}
