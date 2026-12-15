//! Escort objectives, building approaches and boarding the moving train.

use super::{Actor, Allies, Axis, Dispatch, EntityTeam, NativeVehicleGameHost};
use super::{Scenario, role};
use crate::bots::BotScenarioGoal;
use glam::{Quat, Vec3};

impl NativeVehicleGameHost {
    // Rank within the team, including waiting reinforcements. Alternating client slots
    // and casualties must not put every defender on the same assignment.
    fn scenario_rank(&self, id: i32, team: EntityTeam) -> usize {
        self.players
            .iter()
            .filter(|&(&other, p)| {
                other < id && p.team == team && !p.spectator && self.votes.is_bot_client(other)
            })
            .count()
    }

    pub(in crate::vehicles) fn scenario_bot_spawn(
        &self,
        id: i32,
        team: EntityTeam,
    ) -> Option<usize> {
        let s = self.world_ents.scenario.as_ref()?;
        if !self.votes.is_bot_client(id) {
            return None;
        }
        let rank = self.scenario_rank(id, team);
        let task = match role(&s.cfg, team) {
            Axis if s.defend_office(rank) => "intercept",
            Allies if s.station < s.cfg.capture_ms && s.deadline.is_none() && rank % 3 == 2 => {
                "defend"
            }
            _ => return None,
        };
        s.cfg
            .spawns
            .iter()
            .zip(&s.anchors)
            .find(|(r, _)| r.bot.as_deref() == Some(task) && s.condition(&r.when))
            .map(|(_, (i, _))| i + 1)
    }

    pub(in crate::vehicles) fn scenario_bot_goal(&self, id: i32) -> Option<BotScenarioGoal> {
        let s = self.world_ents.scenario.as_ref()?;
        let p = self.players.get(&id)?;
        if s.ending.is_some() || p.spectator || p.health <= 0 {
            return None;
        }
        let actor = Actor {
            id,
            team: role(&s.cfg, p.team),
            pos: p.pm_ps.origin,
            activate: false,
        };
        let goal = s.goal(actor, self.scenario_rank(id, p.team));
        Some(s.next_leg(actor, goal))
    }
}

fn route(target: Vec3) -> BotScenarioGoal {
    BotScenarioGoal {
        target,
        direct: false,
        activate: false,
    }
}

impl Scenario {
    fn defend_office(&self, rank: usize) -> bool {
        self.deadline.is_some() || (self.relay_active() && rank % 3 == 1)
    }

    fn goal(&self, a: Actor, rank: usize) -> BotScenarioGoal {
        // A lone Ally can complete both ends. Larger squads split between the
        // transmitter, receiver and train. Keep the courier on task after a reshuffle.
        let courier = matches!(self.dispatch, Dispatch::Carried(id, _) if id == a.id);
        let relay = self.cfg.zone("sender").is_some() && a.team == Allies && rank % 3 != 2;
        if relay && rank.is_multiple_of(3) && !courier && self.deadline.is_none() {
            match self.dispatch {
                Dispatch::Waiting => {
                    let mut goal = route(self.cfg.point("sender_goal"));
                    goal.activate = self.cfg.inside("sender", a.pos);
                    return goal;
                }
                Dispatch::Dropped(pos, _) if a.pos.distance(pos) < 2400. => return route(pos),
                Dispatch::Ready if a.pos.distance(self.cfg.point("sender")) < 1200. => {
                    return route(self.cfg.point("sender_goal"));
                }
                _ => {}
            }
        }
        let intercept = a.team == Axis && self.defend_office(rank);
        if relay || courier || intercept || self.deadline.is_some() {
            let mut goal = route(self.cfg.point("receiver_goal"));
            goal.activate =
                self.cfg.inside("receiver", a.pos) && (a.team == Axis) == self.connected;
            return goal;
        }
        if self.station < self.cfg.capture_ms {
            let lane = (rank % 3) as f32 - 1.;
            return route(self.cfg.point("capture_goal") + Vec3::X * lane * 72.);
        }
        // Remove the orders slots from the rotation so every coach gets a defender.
        let index = if a.team == Allies {
            rank / 3
        } else if self.relay_active() {
            rank - (rank + 1) / 3
        } else {
            rank
        };
        self.boarding_goal(a.pos, index)
    }

    /// Follow the nearest authored approach. Routes are listed outside-in.
    /// Return to normal navigation as soon as a bot is clear of the last threshold.
    fn next_leg(&self, a: Actor, goal: BotScenarioGoal) -> BotScenarioGoal {
        if goal.activate {
            return goal;
        }
        let goal_id = ["capture", "sender", "receiver"]
            .into_iter()
            .find(|k| self.cfg.inside(k, goal.target));
        let mut best = None;
        let mut distance = f32::INFINITY;
        for path in &self.cfg.approaches {
            let entering = goal_id == Some(path.goal.as_str());
            let exit = path.goal == "exit";
            // Project onto each leg, so crossing the midpoint between widely spaced
            // waypoints never sends an actor back to the point it just left.
            let forward = entering || exit;
            for (i, pair) in path.points.windows(2).enumerate() {
                let (from, to) = if forward {
                    (pair[0], pair[1])
                } else {
                    (pair[1], pair[0])
                };
                let delta = to - from;
                let length = delta.length();
                if length <= 0.001 {
                    continue;
                }
                let along = (a.pos - from).dot(delta) / length;
                let nearest = from + delta * (along / length).clamp(0., 1.);
                let d = a.pos.distance(nearest);
                if d >= distance || d > path.radius || (a.pos.z - nearest.z).abs() > 120. {
                    continue;
                }
                let end = if forward {
                    i + 2 == path.points.len()
                } else {
                    i == 0
                };
                if end && along >= length - 36. {
                    // Past an exit or inside the destination. Resume the actual task.
                    if d <= 36. {
                        distance = d;
                        best = None;
                    }
                    continue;
                }
                if along < -36. && !entering {
                    continue;
                }
                let target = if along < -36. || d > 96. {
                    from
                } else if along >= length - 36. {
                    let next = if forward {
                        Some(i + 2)
                    } else {
                        i.checked_sub(1)
                    };
                    next.and_then(|j| path.points.get(j)).copied().unwrap_or(to)
                } else {
                    to
                };
                distance = d;
                best = Some(BotScenarioGoal {
                    target,
                    direct: true,
                    activate: false,
                });
            }
        }
        if let Some(next) = best {
            return next;
        }
        if let Some(id) = goal_id {
            return self
                .cfg
                .approaches
                .iter()
                .filter(|p| p.goal == id)
                .filter_map(|p| p.points.first())
                .min_by(|a1, b| {
                    a1.distance_squared(a.pos)
                        .total_cmp(&b.distance_squared(a.pos))
                })
                .filter(|p| p.distance(a.pos) > 36. && !self.cfg.inside(id, a.pos))
                .map_or(goal, |p| route(*p));
        }
        goal
    }
    fn boarding_goal(&self, pos: Vec3, index: usize) -> BotScenarioGoal {
        let [inner, outer, _, top, deck] = self.cfg.bounds;
        let height = deck + 24.;
        let outside = (inner + 44.).min((inner + outer) * 0.5);
        // Stay in the aisle once aboard, including when another door becomes nearer.
        for unit in self.cfg.units.iter().filter(|u| u.door.is_some()) {
            let offset = unit.pivot;
            let (centre, yaw) = self.cfg.pose(self.distance - offset);
            let rot = Quat::from_rotation_z(yaw.to_radians());
            let local = rot.inverse() * (pos - centre);
            if local.x.abs() < unit.half_length
                && local.y.abs() < inner * 0.75
                && (deck + 4.0..top.min(height + 80.)).contains(&local.z)
            {
                let mut goal = route(
                    centre
                        + rot
                            * Vec3::new(
                                local
                                    .x
                                    .clamp(-unit.half_length * 0.61, unit.half_length * 0.61),
                                0.,
                                height,
                            ),
                );
                goal.direct = true;
                return goal;
            }
        }

        // Split across available units. Approach from the bot's side and lead the
        // nearer vestibule by travel time, capped to avoid chasing a distant bend.
        let doors: Vec<_> = self.cfg.units.iter().filter(|u| u.door.is_some()).collect();
        if doors.is_empty() {
            let (centre, yaw) = self.cfg.pose(self.distance - self.cfg.units[0].pivot);
            return route(centre + Quat::from_rotation_z(yaw.to_radians()) * Vec3::Y * outside);
        }
        let unit = doors[index % doors.len()];
        let offset = unit.pivot;
        let (centre, yaw) = self.cfg.pose(self.distance - offset);
        let local = Quat::from_rotation_z(-yaw.to_radians()) * (pos - centre);
        let door_x = unit.door.unwrap_or_default().copysign(local.x);
        let side = if local.y < 0. { -1. } else { 1. };
        let dx = local.x - door_x;
        let dy = local.y.abs();
        let beside = dy < outside + 64. && (local.z - height).abs() < 48.;
        let crossing = beside && dx.abs() < 34. && dy < outside + 28.;
        let target_y = if crossing { 0. } else { side * outside };
        let travel = dx.hypot(local.y - target_y) / 320.;
        let distance = if self.blocked {
            self.distance
        } else {
            self.projected_distance(travel.min(6.))
        };
        let (pivot, yaw) = self.cfg.pose(distance - offset);
        let doorway = Vec3::new(door_x, target_y, if crossing { height } else { 24. });
        let mut goal = route(pivot + Quat::from_rotation_z(yaw.to_radians()) * doorway);
        goal.direct = beside && dx.abs() < 220.;
        goal
    }
}

#[cfg(test)]
mod tests {
    use super::super::{fixture, track::*};
    use super::*;
    const OFFICE: Vec3 = Vec3::new(0., 32., 1434.);

    #[test]
    fn long_approach_legs_lead_forward_and_reverse_on_exit() {
        let s = fixture();
        let bot = Actor {
            id: 3,
            team: Allies,
            pos: Vec3::new(-1550., 0., 1432.),
            activate: false,
        };
        let inside = s.next_leg(bot, route(OFFICE));
        assert!(inside.direct && inside.target.x > bot.pos.x);
        let outside = s.next_leg(bot, route(HUT));
        assert!(outside.direct && outside.target.x < bot.pos.x);
    }

    #[test]
    fn defenders_split_across_coaches_and_keep_a_courier() {
        let mut s = Scenario {
            station: STATION_MS,
            ..fixture()
        };
        let bot = Actor {
            id: 3,
            team: Allies,
            pos: HALL,
            activate: false,
        };
        let mut targets = [0.; 3];
        for (i, rank) in [2, 5, 8].into_iter().enumerate() {
            targets[i] = s.goal(bot, rank).target.x;
        }
        assert!(targets[0] < targets[1] && targets[1] < targets[2]);
        assert!(s.goal(bot, 0).target.distance(HUT) < 72.);
        assert!(s.goal(Actor { pos: HUT, ..bot }, 0).activate);
        assert!(s.goal(Actor { pos: OFFICE, ..bot }, 1).activate);
        s.dispatch = Dispatch::Carried(3, HUT);
        assert_eq!(s.goal(bot, 0).target, OFFICE);
        s.dispatch = Dispatch::Delivered;
        s.connected = true;
        s.deadline = Some(35_000);
        let guard = Actor { pos: OFFICE, ..bot };
        assert!(!s.goal(guard, 1).activate);
        assert!(
            s.goal(
                Actor {
                    team: Axis,
                    ..guard
                },
                1
            )
            .activate
        );
    }

    #[test]
    fn boarding_does_not_lead_a_reversing_coach_past_the_station() {
        let s = Scenario {
            station: STATION_MS,
            distance: 40.,
            velocity: -REVERSE_SPEED,
            ..fixture()
        };
        let coach = pose(-PIVOTS[1]).0;
        let approach = coach + Vec3::new(156., -600., 24.);
        let goal = s.boarding_goal(approach, 0);
        assert_eq!(goal.target.x, coach.x + 196.);
    }

    #[test]
    fn boarding_leads_a_moving_door_then_holds_the_aisle() {
        let s = Scenario {
            station: STATION_MS,
            velocity: 90.,
            ..fixture()
        };
        let coach = pose(-PIVOTS[1]).0;
        let door = coach + Vec3::new(196., -110., 24.);
        let goal = s.boarding_goal(door, 0);
        assert!(goal.direct && goal.target.x < door.x);
        assert_eq!(goal.target.y, coach.y);
        let rider = coach + Vec3::new(20., 0., 40.);
        assert_eq!(s.boarding_goal(rider, 2).target, rider);
    }
}
