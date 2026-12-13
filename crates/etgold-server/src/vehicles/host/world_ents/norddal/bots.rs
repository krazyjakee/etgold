//! The train is a moving brush group, so its entrances are absent from static navigation.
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
        (team == Allies
            && s.station < STATION_MS
            && self.votes.is_bot_client(id)
            && self.norddal_rank(id, team) % 3 != 2)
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
        Some(s.goal(actor, self.norddal_rank(id, p.team)))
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
    fn goal(&self, a: Actor, rank: usize) -> BotScenarioGoal {
        // Two of each three Allies cover the railway. The third advances orders,
        // and a courier always finishes the delivery regardless of roster changes.
        let courier = matches!(self.dispatch, Dispatch::Carried(id, _) if id == a.id);
        let orders = a.team == Allies && rank % 3 == 2;
        if courier || self.deadline.is_some() || (orders && self.dispatch == Dispatch::Delivered) {
            let mut goal = route(OFFICE);
            goal.activate = a.office()
                && self.dispatch == Dispatch::Delivered
                && (a.team == Axis) == self.deadline.is_some();
            return goal;
        }
        if orders {
            return route(match self.dispatch {
                Dispatch::Waiting | Dispatch::Ready => HUT - Vec3::Z * 40.,
                Dispatch::Dropped(pos, _) => pos,
                Dispatch::Carried(..) | Dispatch::Delivered => OFFICE,
            });
        }
        if self.station < STATION_MS {
            // The cellar has only a south exit. Clear it before routing up to the hall.
            if a.inside(
                Vec3::new(21632., -10048., 1604.),
                Vec3::new(384., 320., 96.),
            ) {
                return route(Vec3::new(21632., -10496., 1604.));
            }
            let lane = (rank % 3) as f32 - 1.;
            return route(HALL + Vec3::new(lane * 72., 0., -44.));
        }
        // Remove the orders slots from the rotation so every coach gets a defender.
        let index = if a.team == Allies {
            rank - rank / 3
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
        for (i, rank) in [0, 1, 3].into_iter().enumerate() {
            targets[i] = s.goal(bot, rank).target.x;
        }
        assert!(targets[0] < targets[1] && targets[1] < targets[2]);
        assert!(s.goal(bot, 2).target.distance(HUT) < 72.);
        s.dispatch = Dispatch::Carried(3, HUT);
        assert_eq!(s.goal(bot, 0).target, OFFICE);
        s.dispatch = Dispatch::Delivered;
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
