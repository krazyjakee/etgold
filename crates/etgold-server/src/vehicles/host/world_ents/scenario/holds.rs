//! Holds are independent of solid movers and share a bounded public record.
use super::{
    EntityTeam, GS_PLAYING, GameEngineBridge, NativeVehicleGameHost, PmFlags, WorldEntState, side,
};
use crate::bots::BotScenarioGoal;
use etgold_bsp::scenario::Definition;
use etgold_net::scenario::{Progress, SLOT, Scene};
use std::sync::Arc;

#[derive(Debug, Default, Clone)]
pub(in crate::vehicles::host::world_ents) struct Rules {
    def: Option<Arc<Definition>>,
    holds: Vec<Progress>,
    previous: Option<i32>,
    published: String,
    winner: Option<EntityTeam>,
}

impl Rules {
    pub(super) fn new(def: Arc<Definition>) -> Self {
        Self {
            holds: vec![Progress::default(); def.hold.len()],
            def: Some(def),
            ..Default::default()
        }
    }
    pub(in crate::vehicles::host::world_ents) fn active(&self) -> bool {
        self.def
            .as_ref()
            .is_some_and(|d| d.escort.is_some() || !d.hold.is_empty())
    }
    fn available(&self, def: &Definition, i: usize) -> bool {
        let h = &def.hold[i];
        self.holds[i].elapsed < h.duration_ms
            && h.requires.as_ref().is_none_or(|key| {
                def.hold
                    .iter()
                    .zip(&self.holds)
                    .any(|(req, p)| &req.id == key && p.elapsed >= req.duration_ms)
            })
    }
}
impl WorldEntState {
    pub(in crate::vehicles) fn hold_winner(&self) -> Option<EntityTeam> {
        self.rules.winner
    }

    pub(in crate::vehicles::host::world_ents) fn publish_scene(
        &mut self,
        engine: &mut dyn GameEngineBridge,
    ) {
        if !self.rules.active() {
            return;
        }
        let Some(d) = &self.rules.def else { return };
        let body = self.scenario.as_ref().map_or("", |s| s.last_scene.as_str());
        // Quantize only the network copy. Never award progress from rounded time.
        let mut public = self.rules.holds.clone();
        for (v, h) in public.iter_mut().zip(&d.hold) {
            if v.elapsed < h.duration_ms {
                v.elapsed = v.elapsed / 1000 * 1000;
            }
        }
        let value = if d.legacy && !body.is_empty() {
            self.scenario
                .as_ref()
                .and_then(|s| Scene::legacy_escort(body, s.cfg.checkpoint(s.distance).1))
        } else {
            Scene::encode(d.digest, &public, body)
        };
        if let Some(value) = value
            && value != self.rules.published
        {
            engine.set_configstring(SLOT, &value);
            self.rules.published = value;
        }
    }
}
impl NativeVehicleGameHost {
    pub(in crate::vehicles) fn hold_goal(&self, id: i32) -> Option<BotScenarioGoal> {
        let p = self.players.get(&id)?;
        let rules = &self.world_ents.rules;
        let d = rules.def.as_ref()?;
        let (i, _) = d
            .hold
            .iter()
            .enumerate()
            .find(|(i, h)| side(h.team) == p.team && !h.secondary && rules.available(d, *i))?;
        Some(BotScenarioGoal {
            target: d.zones.get(&d.hold[i].zone)?.centre,
            direct: false,
            activate: false,
        })
    }

    pub(in crate::vehicles::host::world_ents) fn step_holds(
        &mut self,
        now: i32,
        clients: &[i32],
        engine: &mut dyn GameEngineBridge,
    ) {
        let rules = &mut self.world_ents.rules;
        if rules.holds.is_empty() || rules.winner.is_some() {
            return;
        }
        if engine.cvar_string("gamestate").trim().parse().ok() != Some(GS_PLAYING) {
            rules.previous = None;
            return;
        }
        let Some(d) = rules.def.clone() else { return };
        let dt = now
            .saturating_sub(rules.previous.replace(now).unwrap_or(now))
            .clamp(0, 200);
        let mut completed = Vec::new();
        // Work backwards: prerequisites must precede dependents, so an unlock
        // cannot retroactively credit the interval that ended this frame.
        for (i, h) in d.hold.iter().enumerate().rev() {
            if !rules.available(&d, i) {
                continue;
            }
            let Some(zone) = d.zones.get(&h.zone) else {
                continue;
            };
            let mut friends = 0usize;
            let mut enemy = false;
            for p in clients.iter().filter_map(|id| self.players.get(id)) {
                if p.spectator
                    || p.team == EntityTeam::Neutral
                    || p.seat.is_some()
                    || p.health <= 0
                    || p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    || !zone.contains(p.pm_ps.origin)
                {
                    continue;
                }
                if p.team == side(h.team) {
                    friends += 1
                } else {
                    enemy = true
                }
            }
            let v = &mut rules.holds[i];
            v.contested = enemy && friends > 0;
            v.rate = if enemy {
                0
            } else {
                friends.min(h.max_contributors) as u8
            };
            v.elapsed = (v.elapsed + dt * i32::from(v.rate)).min(h.duration_ms);
            if v.elapsed == h.duration_ms {
                v.rate = 0;
                completed.push(i);
                if h.win {
                    rules.winner = Some(side(h.team))
                }
            }
        }
        for i in completed.into_iter().rev() {
            let h = &d.hold[i];
            if let Some(target) = &h.on_complete_target {
                self.fire_target(target, None, now, engine.collision_world());
            }
            for cue in &d.cue {
                if cue.on.strip_suffix(".completed") == Some(h.id.as_str()) {
                    self.team_voice(side(cue.team), &cue.sound, now, engine);
                }
            }
        }
    }
}
