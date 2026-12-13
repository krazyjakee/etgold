mod brain;
mod detour;
mod foot;
mod vehicle;

use std::collections::HashMap;

use super::BotRuntime;
use super::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use crate::territory::{ExpandedFireteamManager, TerritoryEngine};

impl BotRuntime {
    pub(super) fn step_single_bot(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &HashMap<usize, usize>,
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
                brain.foot_anchor = None;
                brain.approach_anchor = None;
                brain.foot_escape = None;
                brain.resupply_retry_ms = 0;
            }
            if obs.alive && !brain.was_alive {
                let was_revived = brain.was_wounded;
                brain.medic.on_spawn();
                brain.field_ops.on_spawn(was_revived);
                brain.perception.reset();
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
