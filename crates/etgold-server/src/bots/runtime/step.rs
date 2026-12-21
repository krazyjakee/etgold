mod brain;
mod detour;
mod foot;
mod formation;
mod vehicle;

pub(super) use detour::{HullFootprint, TickHull};
pub(super) use formation::Formation;

use super::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use super::{BotRuntime, SlotIndexMap};
use crate::bots::squad::VoiceMacro;
use crate::territory::{ExpandedFireteamManager, TerritoryEngine};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Request {
    #[default]
    Satisfied,
    Pending,
    Sent,
}

impl Request {
    fn observe(&mut self, needed: bool, fresh: bool) {
        if !needed {
            *self = Self::Satisfied;
        } else if fresh || *self == Self::Satisfied {
            *self = Self::Pending;
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct SupportRequests {
    medic: Request,
    ammo: Request,
}

impl SupportRequests {
    fn observe(&mut self, health: i32, max_health: i32, ammo: f32, fresh: bool) {
        self.medic
            .observe(health > 0 && health < (max_health * 45) / 100, fresh);
        self.ammo.observe(ammo < 0.15, fresh);
    }

    fn next(&self) -> Option<VoiceMacro> {
        if self.medic == Request::Pending {
            Some(VoiceMacro::NeedMedic)
        } else if self.ammo == Request::Pending {
            Some(VoiceMacro::NeedAmmo)
        } else {
            None
        }
    }

    fn sent(&mut self, request: VoiceMacro) {
        match request {
            VoiceMacro::NeedMedic => self.medic = Request::Sent,
            VoiceMacro::NeedAmmo => self.ammo = Request::Sent,
            _ => {}
        }
    }
}

impl BotRuntime {
    pub(super) fn step_single_bot(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &SlotIndexMap,
        territory_engine: Option<&TerritoryEngine>,
        fireteams: Option<&ExpandedFireteamManager>,
    ) -> Option<BotStepAction> {
        // Free scarce jobs before the next reinforcement wave.
        if !obs.alive {
            self.release_classic_job(slot);
        }
        {
            let brain = self.brains.entry(slot).or_default();
            if !obs.alive || obs.seat.is_some() {
                brain.formation = None;
                brain.foot_anchor = None;
                brain.approach_anchor = None;
                brain.foot_escape = None;
                brain.resupply_retry_ms = 0;
            }
            // Re-arm each request independently, including while mounted. A revive
            // can leave the same shortage in place, a reinforcement starts fresh.
            if obs.alive {
                let fresh = !brain.was_alive && !brain.was_wounded;
                brain
                    .requests
                    .observe(obs.health, obs.max_health, obs.ammo_fraction, fresh);
            }
            if obs.alive && !brain.was_alive {
                let was_revived = brain.was_wounded;
                brain.medic.on_spawn();
                brain.field_ops.on_spawn(was_revived);
                brain.aim.reset();
                brain.motion = Default::default();
                brain.vehicle_driver.reset();
                brain.immobilized_ms = 0;
                brain.prev_vehicle_pos = None;
                brain.last_vehicle_holding = false;
                brain.last_vehicle_reversing = false;
            }
            if obs.alive && obs.health < brain.last_health {
                brain.last_damage_ms = ctx.level_time_ms;
                brain.last_damage_yaw = Some(obs.view_angles.y + 180.0);
            }
            brain.last_health = obs.health;
            brain.was_alive = obs.alive;
            brain.was_wounded = obs.wounded;
            if brain
                .pending_human_assist
                .is_some_and(|(_, exp)| ctx.level_time_ms >= exp)
            {
                brain.pending_human_assist = None;
            }
        }

        if obs.alive
            && let Some(seat) = obs.seat
            && let Some(vehicle) = ctx
                .vehicles
                .iter()
                .find(|v| v.entity_num == seat.vehicle_entity_num)
        {
            self.brains.entry(slot).or_default().motion = Default::default();
            return Some(self.step_seated_vehicle_bot(slot, obs, seat, vehicle, ctx));
        }

        self.step_foot_bot(slot, obs, ctx, player_by_slot, territory_engine, fireteams)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_retry_until_sent_then_wait_for_independent_recovery() {
        use VoiceMacro::{NeedAmmo, NeedMedic};
        let mut requests = SupportRequests::default();
        requests.observe(20, 100, 0.1, true);
        assert_eq!(requests.next(), Some(NeedMedic));
        requests.observe(21, 100, 0.1, false);
        assert_eq!(requests.next(), Some(NeedMedic));
        requests.sent(NeedMedic);
        assert_eq!(requests.next(), Some(NeedAmmo));
        requests.sent(NeedAmmo);
        requests.observe(30, 100, 0.12, false);
        assert_eq!(requests.next(), None);
        requests.observe(45, 100, 0.12, false);
        requests.observe(30, 100, 0.12, false);
        assert_eq!(requests.next(), Some(NeedMedic));
        requests.sent(NeedMedic);
        requests.observe(30, 100, 0.15, false);
        requests.observe(30, 100, 0.10, false);
        assert_eq!(requests.next(), Some(NeedAmmo));
    }
}
