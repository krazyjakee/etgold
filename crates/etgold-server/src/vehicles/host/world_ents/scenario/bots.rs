//! Escort objectives, building approaches and boarding the moving train.

use super::{Actor, Allies, Axis, Dispatch, EntityTeam, NativeVehicleGameHost};
use super::{Scenario, role};
use crate::bots::BotScenarioGoal;
use glam::{Quat, Vec3};

const SQUAD_SIZE: usize = 6;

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
            Allies if s.station < s.cfg.capture_ms && s.defender_slot(rank).is_some() => "defend",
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
    // Keep the first pair on the relay, even during the countdown. The other
    // four spawn at the hall while available, then cover consecutive coaches.
    fn defender_slot(&self, rank: usize) -> Option<usize> {
        if self.relay_closed || self.cfg.zone("sender").is_none() {
            return Some(rank);
        }
        let slot = (rank % SQUAD_SIZE).checked_sub(2)?;
        Some(rank / SQUAD_SIZE * (SQUAD_SIZE - 2) + slot)
    }

    fn defend_office(&self, rank: usize) -> bool {
        self.deadline.is_some() || (self.relay_active() && rank % 3 == 1)
    }

    fn goal(&self, a: Actor, rank: usize) -> BotScenarioGoal {
        // A lone Ally can complete both ends. Keep the courier on task after a reshuffle.
        let courier = matches!(self.dispatch, Dispatch::Carried(id, _) if id == a.id);
        let train_slot = match a.team {
            Allies => self.defender_slot(rank),
            Axis if self.defend_office(rank) => None,
            Axis if self.relay_active() => Some(rank - (rank + 1) / 3),
            _ => Some(rank),
        };
        if a.team == Allies
            && train_slot.is_none()
            && rank.is_multiple_of(SQUAD_SIZE)
            && !courier
            && self.deadline.is_none()
        {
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
        let Some(index) = train_slot.filter(|_| !courier) else {
            let mut goal = route(self.cfg.point("receiver_goal"));
            goal.activate =
                self.cfg.inside("receiver", a.pos) && (a.team == Axis) == self.connected;
            return goal;
        };
        if self.station < self.cfg.capture_ms {
            let lane = (rank % 3) as f32 - 1.;
            return route(self.cfg.point("capture_goal") + Vec3::X * lane * 72.);
        }
        self.boarding_goal(a.pos, index)
    }

    /// Follow the nearest authored approach. Routes are listed outside-in.
    /// Return to normal navigation as soon as a bot is clear of the last threshold.
    fn next_leg(&self, a: Actor, goal: BotScenarioGoal) -> BotScenarioGoal {
        // A bridge stair approach overlaps the rail deck. Never pull a bot
        // off a moving coach or out of a doorway to follow it in reverse.
        if goal.direct || goal.activate {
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
            // Spawn rows straddle the first point. Funnel the rear rows toward the
            // doorway too, and retire the entire route once clear. Otherwise a previous
            // segment inside the search radius can pull a bot back into the shelter.
            if exit && let [.., prev, last] = path.points.as_slice() {
                let outward = (*last - *prev).normalize_or_zero();
                if (a.pos - *last).dot(outward) >= -36. {
                    continue;
                }
            }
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
                if along < -36. && !(entering || exit && i == 0) {
                    continue;
                }
                let target = if !exit && (along < -36. || d > 96.) {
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

    // Follow the track beside the consist. A straight line to a distant door
    // can run through the locomotive or cut across the inside of a bend.
    fn rail_approach(&self, pos: Vec3, door: f32, outside: f32) -> Option<BotScenarioGoal> {
        let [inner, outer, _, _, _] = self.cfg.bounds;
        // Project onto the local tangent, then refine on bends. Fall back to
        // normal navigation if the projection doesn't land on the rail deck.
        let mut along = door;
        for _ in 0..4 {
            let (centre, yaw) = self.cfg.pose(along);
            let local = Quat::from_rotation_z(-yaw.to_radians()) * (pos - centre);
            if local.x.abs() > 16. {
                along -= local.x;
                continue;
            }
            if local.y.abs() > outer || (local.z - 24.).abs() > 48. {
                break;
            }
            // Clear the nose before running lengthwise alongside the train.
            let step = if local.y.abs() < inner + 8. {
                0.
            } else {
                (door - along).clamp(-256., 256.)
            };
            let (pivot, yaw) = self.cfg.pose(along + step);
            let side = Vec3::new(0., outside.copysign(local.y), 24.);
            return Some(BotScenarioGoal {
                target: pivot + Quat::from_rotation_z(yaw.to_radians()) * side,
                direct: true,
                activate: false,
            });
        }
        None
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
        if dx.abs() >= 220.
            && let Some(approach) =
                self.rail_approach(pos, self.distance - offset - door_x, outside)
        {
            return approach;
        }
        let beside = dy < outer && (local.z - height).abs() < 48.;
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
    use super::super::{TrainControl, fixture, track::*};
    use super::*;
    const OFFICE: Vec3 = Vec3::new(0., 32., 1434.);

    #[test]
    fn spawn_routes_lead_every_row_out_and_release_beyond_the_door() {
        let s = fixture();
        for path in s.cfg.approaches.iter().filter(|p| p.goal == "exit") {
            let start = path.points[0];
            let end = *path.points.last().unwrap();
            let forward = (end - start).normalize();
            let side = Vec3::Z.cross(forward);
            let goal = route(HUT);
            let at = |pos| {
                s.next_leg(
                    Actor {
                        id: 1,
                        team: Allies,
                        pos,
                        activate: false,
                    },
                    goal,
                )
            };
            // The six-by-four grids in greybox.py and railway.py. The cellar's
            // wide mouth runs perpendicular to the two shelter doorways.
            let cellar = forward.y.abs() > 0.9;
            for x in 0..6 {
                for y in 0..4 {
                    let dx = (x as f32 - 2.5) * if cellar { 70. } else { 80. };
                    let dy = (y as f32 - 1.5) * if cellar { 60. } else { 80. };
                    let pos = start + Vec3::new(dx, dy, if cellar { 0. } else { 4. });
                    let next = at(pos);
                    assert!(next.direct && (next.target - pos).dot(forward) > 0.);
                }
            }
            let pos = start + forward * 200. + side * 115.;
            assert!((at(pos).target - pos).dot(forward) > 0.);
            assert!(!at(end + forward * 64.).direct);
        }
    }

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
        let targets = [2, 3, 4, 5].map(|rank| s.goal(bot, rank).target);
        for (target, pivot) in targets
            .iter()
            .zip([PIVOTS[1], PIVOTS[2], PIVOTS[3], PIVOTS[1]])
        {
            let coach = pose(-pivot).0;
            assert_eq!((target.x - coach.x).abs(), 196.);
            assert_eq!((target.y - coach.y).abs(), 116.);
        }
        assert!(s.goal(bot, 0).target.distance(HUT) < 72.);
        assert!(s.goal(Actor { pos: HUT, ..bot }, 0).activate);
        assert!(s.goal(Actor { pos: OFFICE, ..bot }, 1).activate);
        s.dispatch = Dispatch::Carried(3, HUT);
        assert_eq!(s.goal(bot, 0).target, OFFICE);
        assert_eq!(s.goal(bot, 4).target, OFFICE);
        s.dispatch = Dispatch::Delivered;
        s.connected = true;
        s.deadline = Some(35_000);
        assert_eq!([2, 3, 4, 5].map(|rank| s.goal(bot, rank).target), targets);
        assert_eq!(s.goal(bot, 0).target, OFFICE);
        assert_eq!(s.goal(bot, 1).target, OFFICE);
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
    fn former_courier_and_office_guard_rejoin_the_train_after_crossing() {
        let mut s = Scenario {
            station: STATION_MS,
            dispatch: Dispatch::Carried(3, HUT),
            connected: true,
            ..fixture()
        };
        s.distance = s.cfg.relay_end_distance.unwrap();
        s.close_relay(&[]);
        for (rank, pos) in [(0, HUT), (1, OFFICE)] {
            let bot = Actor {
                id: 3 + rank as i32,
                team: Allies,
                pos,
                activate: false,
            };
            let goal = s.goal(bot, rank);
            assert!(!goal.activate);
            assert_eq!(goal.target, s.boarding_goal(pos, rank).target);
        }
    }

    #[test]
    fn approaching_from_ahead_clears_the_engine_then_follows_the_bend() {
        let s = Scenario {
            station: STATION_MS,
            distance: 7400.,
            velocity: TRAIN_SPEED,
            ..fixture()
        };
        let (ahead, yaw) = pose(s.distance + 180.);
        let side = Quat::from_rotation_z(yaw.to_radians()) * Vec3::Y;
        let clear = s.boarding_goal(ahead + side * 12. + Vec3::Z * 24., 2);
        assert!(clear.direct && (clear.target - ahead).dot(side) > s.cfg.bounds[0]);
        let alongside = s.boarding_goal(clear.target, 2);
        let (expected, yaw) = pose(s.distance + 180. - 256.);
        let local = Quat::from_rotation_z(-yaw.to_radians()) * (alongside.target - expected);
        assert!(alongside.direct && local.x.abs() < 36. && local.y > s.cfg.bounds[0]);
    }

    #[test]
    fn bridge_boarder_contests_then_reverses_without_taking_office_stairs() {
        let mut s = Scenario {
            station: STATION_MS,
            distance: BRIDGE + PIVOTS[1] + 450.,
            ..fixture()
        };
        let coach = pose(s.distance - PIVOTS[1]).0;
        let mut bot = Actor {
            id: 3,
            team: Allies,
            pos: coach + Vec3::new(196., -116., 24.),
            activate: false,
        };
        let cross = s.next_leg(bot, s.goal(bot, 2));
        assert!(cross.direct && cross.target.distance(coach + Vec3::new(196., 0., 40.)) < 1.);
        bot.pos = cross.target;
        let escort = Actor {
            id: 4,
            team: Axis,
            pos: coach + Vec3::Z * 40.,
            activate: false,
        };
        s.advance(0, &[bot, escort], s.distance);
        assert_eq!(s.train_control, TrainControl::Contested);
        let hold = s.next_leg(bot, s.goal(bot, 2));
        assert!(hold.direct && hold.target.distance(escort.pos) < 160.);
        bot.pos = hold.target;
        s.advance(100, &[bot], s.distance);
        assert_eq!(s.train_control, TrainControl::Reverse);
        assert_eq!(s.velocity, -REVERSE_SPEED);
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
