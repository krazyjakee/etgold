//! Host-side runtime handling for `egw_carryable` and `egw_dropoff_zone` entities.

use std::collections::HashMap;

use etgold_physics::{CollisionWorld, MASK_SOLID, PmFlags, bg_add_predictable_event};
use glam::Vec3;

use crate::interest::EntityTeam;
use crate::objectives::{CarryableTouchResult, PW_BLUEFLAG, PW_REDFLAG};
use crate::vehicles::NativeVehicleGameHost;
use crate::vehicles::host::xp_stats::SK_BATTLE_SENSE;
use crate::vehicles::ordnance::EV_ITEM_PICKUP;

impl NativeVehicleGameHost {
    /// Voluntarily drop any `egw_carryable` held by `client_num` (`dropobj` command).
    pub fn drop_carried_objective(
        &mut self,
        client_num: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some((origin, team)) = self
            .players
            .get(&client_num)
            .filter(|p| !p.spectator && p.health > 0 && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO))
            .map(|p| (p.pm_ps.origin, p.team))
        else {
            return false;
        };
        if team == EntityTeam::Neutral {
            return false;
        }
        let drop_pos = ground_drop_origin(origin, world);
        if self
            .objectives
            .drop_carried_by(client_num, Some(drop_pos), level_time, true)
            .is_none()
        {
            return false;
        }
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.powerups[PW_REDFLAG] = 0;
            p.wire_ps.powerups[PW_BLUEFLAG] = 0;
        }
        true
    }

    /// Per-frame `egw_carryable` & `egw_dropoff_zone` upkeep: drop on carrier death / disconnect /
    /// team-switch, return timed-out items, handle pickup / defender-return / dropoff delivery,
    /// and keep `PW_REDFLAG` / `PW_BLUEFLAG` synced on player states.
    pub(super) fn tick_carryables(&mut self, level_time: i32, world: &dyn CollisionWorld) {
        if !self.objectives.has_carryables() {
            return;
        }
        // 1. Auto-drop if the carrier died, disconnected, switched teams, or entered limbo/spec.
        let carriers: Vec<(usize, i32, EntityTeam, Vec3)> = self
            .objectives
            .carryables()
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                c.carrier()
                    .map(|(cid, team)| (i, cid, team, c.last_carrier_pos))
            })
            .collect();
        for (c_idx, cid, carried_team, fallback_pos) in carriers {
            let valid = self.players.get(&cid).filter(|p| {
                !p.spectator
                    && p.health > 0
                    && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    && p.team == carried_team
            });
            if let Some(p) = valid {
                self.objectives.update_carrier_position(cid, p.pm_ps.origin);
            } else {
                let raw_pos = self
                    .players
                    .get(&cid)
                    .map_or(fallback_pos, |p| p.pm_ps.origin);
                let drop_pos = ground_drop_origin(raw_pos, world);
                self.objectives
                    .drop_carryable(c_idx, drop_pos, level_time, None);
                if let Some(p) = self.players.get_mut(&cid) {
                    p.wire_ps.powerups[PW_REDFLAG] = 0;
                    p.wire_ps.powerups[PW_BLUEFLAG] = 0;
                }
            }
        }

        // 2. Auto-return dropped carryables past `return_time_ms`.
        let _ = self.objectives.tick_carryable_timeouts(level_time);

        // 3. Evaluate living players for dropoff deliveries and pickup / defender return touches.
        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();
        for cid in cids {
            let Some((origin, team, on_foot)) = self
                .players
                .get(&cid)
                .filter(|p| {
                    !p.spectator && p.health > 0 && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                })
                .map(|p| (p.pm_ps.origin, p.team, p.seat.is_none()))
            else {
                continue;
            };
            if self.objectives.carried_by(cid).is_some() {
                if self
                    .objectives
                    .try_deliver_carryable(cid, team, origin)
                    .is_some()
                {
                    if let Some(p) = self.players.get_mut(&cid) {
                        p.wire_ps.powerups[PW_REDFLAG] = 0;
                        p.wire_ps.powerups[PW_BLUEFLAG] = 0;
                    }
                    self.add_skill_points(cid, SK_BATTLE_SENSE, 7.5, "securing an objective");
                }
            } else if on_foot
                && let Some(CarryableTouchResult::PickedUp {
                    powerup_slot,
                    item_index,
                    ..
                }) = self
                    .objectives
                    .try_touch_carryable(cid, team, origin, level_time)
                && let Some(p) = self.players.get_mut(&cid)
            {
                p.wire_ps.powerups[PW_REDFLAG] = 0;
                p.wire_ps.powerups[PW_BLUEFLAG] = 0;
                p.wire_ps.powerups[powerup_slot] = i32::MAX;
                bg_add_predictable_event(&mut p.pm_ps, EV_ITEM_PICKUP, item_index);
                p.push_entity_event(EV_ITEM_PICKUP, item_index);
            }
        }

        // 4. Keep `PW_REDFLAG` / `PW_BLUEFLAG` powerups synchronized across all connected players.
        let carried_slots: HashMap<i32, usize> = self
            .objectives
            .carryables()
            .iter()
            .filter_map(|c| c.carrier().map(|(cid, _)| (cid, c.def.wire_powerup_slot())))
            .collect();
        for (&cid, p) in &mut self.players {
            match carried_slots.get(&cid).copied() {
                Some(slot) => {
                    p.wire_ps.powerups[PW_REDFLAG] = if slot == PW_REDFLAG { i32::MAX } else { 0 };
                    p.wire_ps.powerups[PW_BLUEFLAG] =
                        if slot == PW_BLUEFLAG { i32::MAX } else { 0 };
                }
                None => {
                    p.wire_ps.powerups[PW_REDFLAG] = 0;
                    p.wire_ps.powerups[PW_BLUEFLAG] = 0;
                }
            }
        }
    }

    /// Per-frame `egw_capture_flag` / `team_WOLF_checkpoint` upkeep: evaluate `lock_on_objectives`
    /// stage locks and let living on-foot players capture unlocked forward flags on touch.
    pub(super) fn tick_capture_flags(&mut self, level_time: i32) {
        if !self.objectives.has_capture_flags() {
            return;
        }
        self.objectives.advance_flags(level_time);
        let _ = self.objectives.tick_capture_flag_locks();

        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();
        for cid in cids {
            let Some((origin, team)) = self
                .players
                .get(&cid)
                .filter(|p| {
                    !p.spectator
                        && p.health > 0
                        && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                        && p.seat.is_none()
                })
                .map(|p| (p.pm_ps.origin, p.team))
            else {
                continue;
            };
            if self
                .objectives
                .try_touch_capture_flag(cid, team, origin)
                .is_some()
            {
                self.add_skill_points(cid, SK_BATTLE_SENSE, 3.0, "capturing a forward flag");
            }
        }
    }
}

/// Drop a carryable onto the floor below `origin` (`MASK_SOLID`), keeping `origin` if already
/// inside solid or over a void.
fn ground_drop_origin(origin: Vec3, world: &dyn CollisionWorld) -> Vec3 {
    if !origin.is_finite() {
        return Vec3::ZERO;
    }
    let end = origin - Vec3::new(0.0, 0.0, 128.0);
    let tr = world.box_trace(
        origin,
        end,
        Vec3::new(-16.0, -16.0, 0.0),
        Vec3::new(16.0, 16.0, 32.0),
        0,
        MASK_SOLID,
    );
    if !tr.start_solid && !tr.all_solid && tr.fraction < 1.0 && tr.end_pos.is_finite() {
        tr.end_pos
    } else {
        origin
    }
}
