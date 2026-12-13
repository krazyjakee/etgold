//! Norddal objectives, building approaches and boarding the moving train.
mod buildings;

use super::{Actor, Allies, Axis, Dispatch, EntityTeam, HALL, HUT, NativeVehicleGameHost};
use super::{PIVOTS, STATION_MS, Scenario, pose};
use crate::bots::BotScenarioGoal;
use glam::{Quat, Vec3};

const OFFICE: Vec3 = Vec3::new(0., 32., 1434.);

impl NativeVehicleGameHost {
    // Rank within the team, including waiting reinforcements. Alternating client slots
    // and casualties must not put every defender on the same assignment.
    fn norddal_rank(&self, id: i32, team: EntityTeam) -> usize {
        self.players
            .iter()
            .filter(|&(&other, p)| {
                other < id && p.team == team && !p.spectator && self.votes.is_bot_client(other)
            })
            .count()
    }

    pub(in crate::vehicles) fn norddal_bot_spawn(
        &self,
        id: i32,
        team: EntityTeam,
    ) -> Option<usize> {
        let s = self.world_ents.scenario.as_ref()?;
        if !self.votes.is_bot_client(id) {
            return None;
        }
        let rank = self.norddal_rank(id, team);
        if team == Axis && s.defend_office(rank) {
            return Some(5);
        }
        (team == Allies && s.station < STATION_MS && s.deadline.is_none() && rank % 3 == 2)
            .then_some(6)
    }

    pub(in crate::vehicles) fn norddal_bot_goal(&self, id: i32) -> Option<BotScenarioGoal> {
        let s = self.world_ents.scenario.as_ref()?;
        let p = self.players.get(&id)?;
        if s.ending.is_some() || p.spectator || p.health <= 0 {
            return None;
        }
        let actor = Actor {
            id,
            team: p.team,
            pos: p.pm_ps.origin,
            activate: false,
        };
        let goal = s.goal(actor, self.norddal_rank(id, p.team));
        Some(buildings::next_leg(actor, goal))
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
        let relay = a.team == Allies && rank % 3 != 2;
        if relay && rank.is_multiple_of(3) && !courier && self.deadline.is_none() {
            match self.dispatch {
                Dispatch::Waiting => {
                    let mut goal = route(HUT - Vec3::Z * 40.);
                    goal.activate = a.hut();
                    return goal;
                }
                Dispatch::Dropped(pos, _) if a.pos.distance(pos) < 2400. => return route(pos),
                Dispatch::Ready if a.pos.distance(HUT) < 1200. => {
                    return route(HUT - Vec3::Z * 40.);
                }
                _ => {}
            }
        }
        let intercept = a.team == Axis && self.defend_office(rank);
        if relay || courier || intercept || self.deadline.is_some() {
            let mut goal = route(OFFICE);
            goal.activate = a.office() && (a.team == Axis) == self.connected;
            return goal;
        }
        if self.station < STATION_MS {
            let lane = (rank % 3) as f32 - 1.;
            return route(HALL + Vec3::new(lane * 72., 0., -44.));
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

    fn boarding_goal(&self, pos: Vec3, index: usize) -> BotScenarioGoal {
        // Stay in the aisle once aboard, including when another door becomes nearer.
        for &offset in &PIVOTS[1..] {
            let (centre, yaw) = pose(self.distance - offset);
            let rot = Quat::from_rotation_z(yaw.to_radians());
            let local = rot.inverse() * (pos - centre);
            if local.x.abs() < 256. && local.y.abs() < 54. && (20.0..120.0).contains(&local.z) {
                let mut goal = route(centre + rot * Vec3::new(local.x.clamp(-156., 156.), 0., 40.));
                goal.direct = true;
                return goal;
            }
        }

        // Split across all three coaches. Approach from the bot's side and lead the
        // nearer vestibule by travel time, capped to avoid chasing a distant bend.
        let offset = PIVOTS[1 + index % 3];
        let (centre, yaw) = pose(self.distance - offset);
        let local = Quat::from_rotation_z(-yaw.to_radians()) * (pos - centre);
        let door_x = if local.x < 0. { -196. } else { 196. };
        let side = if local.y < 0. { -1. } else { 1. };
        let dx = local.x - door_x;
        let dy = local.y.abs();
        let beside = dy < 180. && (local.z - 40.).abs() < 48.;
        let crossing = beside && dx.abs() < 34. && dy < 144.;
        let target_y = if crossing { 0. } else { side * 116. };
        let travel = dx.hypot(local.y - target_y) / 320.;
        let distance = if self.blocked {
            self.distance
        } else {
            self.projected_distance(travel.min(6.))
        };
        let (pivot, yaw) = pose(distance - offset);
        let doorway = Vec3::new(door_x, target_y, if crossing { 40. } else { 24. });
        let mut goal = route(pivot + Quat::from_rotation_z(yaw.to_radians()) * doorway);
        goal.direct = beside && dx.abs() < 220.;
        goal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defenders_split_across_coaches_and_keep_a_courier() {
        let mut s = Scenario {
            station: STATION_MS,
            ..Default::default()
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
            velocity: -super::super::REVERSE_SPEED,
            ..Default::default()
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
            ..Default::default()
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
