//! Short approaches in the local frames of greybox.py. The middle bridge span is a
//! moving inline model, so its floor and offset doors cannot be inferred from the navmesh.
use super::{Actor, BotScenarioGoal, HALL, HUT, OFFICE, Vec3, route};

const HALL_FLOOR: Vec3 = Vec3::new(HALL.x, HALL.y, 1822.);
const HUT_FLOOR: Vec3 = Vec3::new(HUT.x, HUT.y, 542.);

// Only commit to a straight leg on an authored clear aisle. Aim beyond the
// threshold so the 28-unit arrival radius never stops a player in the doorway.
fn aisle(target: Vec3) -> BotScenarioGoal {
    BotScenarioGoal {
        direct: true,
        ..route(target)
    }
}

pub(super) fn next_leg(a: Actor, goal: BotScenarioGoal) -> BotScenarioGoal {
    let pos = a.pos;
    // Leave the starting quarters through the end facing the trail. A straight
    // line from a rear spawn to the ice or station cuts through a side wall.
    for (centre, side) in [
        (Vec3::new(-9728., 1536., 1694.), 1.),
        (Vec3::new(24832., -10496., 1886.), -1.),
    ] {
        let p = pos - centre;
        if p.x.abs() < 352. && p.y.abs() < 228. && p.z.abs() < 70. {
            let x = if p.y.abs() > 36. { 264. } else { 432. };
            return aisle(centre + Vec3::X * (x * side));
        }
    }
    if a.inside(
        Vec3::new(21632., -10048., 1604.),
        Vec3::new(384., 320., 96.),
    ) {
        return aisle(Vec3::new(21632., -10496., 1604.));
    }
    let hall = pos - HALL_FLOOR;
    let taking_hall = (goal.target - HALL_FLOOR)
        .abs()
        .cmple(Vec3::new(80., 8., 8.))
        .all();
    if hall.z.abs() < 72. && hall.x.abs() < 1100. && hall.y.abs() < 432. {
        if a.hall() {
            // Go around the ticket counters, staying on the current side.
            if hall.x.abs() > 86. {
                if hall.y.abs() < 54. {
                    return aisle(HALL_FLOOR + Vec3::new(hall.x.signum() * 416., -88., 0.));
                }
                return aisle(HALL_FLOOR + Vec3::Y * (hall.y.signum() * 88.));
            }
            if hall.y.abs() > 120. && (taking_hall || hall.x.abs() > 45.) {
                return aisle(HALL_FLOOR + Vec3::Y * (hall.y.signum() * 72.));
            }
            if !taking_hall {
                return aisle(HALL_FLOOR + Vec3::Y * 300.);
            }
        } else if !taking_hall && hall.x.abs() < 64. && (180.0..240.0).contains(&hall.y) {
            // Clear the north jamb before turning along the platform to a coach.
            return aisle(HALL_FLOOR + Vec3::Y * 300.);
        } else if taking_hall {
            if hall.x.abs() >= 500. {
                let side = hall.x.signum();
                if hall.y.abs() > 38. || hall.x.abs() > 640. {
                    return route(HALL_FLOOR + Vec3::new(side * 576., -8., 0.));
                }
                return aisle(HALL_FLOOR + Vec3::new(side * 416., -8., 0.));
            }
            let side = hall.y.signum();
            if hall.x.abs() > 40. {
                return route(HALL_FLOOR + Vec3::Y * (side * 300.));
            }
            return aisle(HALL_FLOOR + Vec3::Y * (side * 72.));
        }
    }

    let hut = pos - HUT_FLOOR;
    if hut.z.abs() < 72. && hut.x.abs() < 384. && hut.y.abs() < 320. {
        let side = hut.x.signum();
        if goal.target.distance(HUT_FLOOR) < 8. {
            if hut.x.abs() < 132. && hut.y.abs() < 100. {
                return goal;
            }
            // Both long walls are solid. Clear the corner before turning north/south.
            if hut.x.abs() < 180. && hut.y.abs() >= 112. {
                return aisle(HUT_FLOOR + Vec3::new(side * 224., hut.y.signum() * 184., 0.));
            }
            if hut.y.abs() > 32. {
                return aisle(HUT_FLOOR + Vec3::X * (side * 224.));
            }
            return aisle(HUT_FLOOR);
        }
        if goal.target == OFFICE && hut.x.abs() < 190. && hut.y.abs() < 112. {
            // The south road starts behind a blank wall. Leave by the near end first.
            if hut.y.abs() > 32. && hut.x.abs() < 132. {
                return aisle(HUT_FLOOR);
            }
            return aisle(HUT_FLOOR + Vec3::X * (side * 224.));
        }
    }
    if goal.target == OFFICE {
        let mut leg = office_leg(pos, goal);
        if leg.target == OFFICE {
            // Spread defenders along the room, away from the two doorways and desk.
            let slot = a.id.rem_euclid(6);
            leg.target += Vec3::new(
                ((slot % 3) - 1) as f32 * 96.,
                (slot / 3) as f32 * 64. - 32.,
                0.,
            );
        }
        return leg;
    }
    // Once Axis cut the link, release the extra defenders back to the train.
    if pos.x.abs() <= 2824.
        && pos.y.abs() <= 416.
        && pos.z >= 1376.
        && (pos.z < 1740. || (pos.y < -224. && pos.x.abs() < 2720.))
    {
        let side = pos.x.signum();
        let x = pos.x.abs();
        let door_y = 32. + side * 44.;
        let (dx, y, z) = if x < 164. && (pos.y - door_y).abs() > 28. {
            (128., door_y, 1432.)
        } else if x < 260. {
            (304., door_y, 1432.)
        } else if x < 1760. {
            (1808., 0., 1432.)
        } else if pos.y > -264. {
            (1808., -304., 1432.)
        } else {
            (2784., -304., 1816.)
        };
        return aisle(Vec3::new(side * dx, y, z));
    }
    goal
}

fn office_leg(pos: Vec3, goal: BotScenarioGoal) -> BotScenarioGoal {
    let side = pos.x.signum();
    let x = pos.x.abs();
    let point = |x, y, z| Vec3::new(side * x, y, z);
    // Approach from either bank. The top rail has a gap only beyond |x| = 2688.
    if x > 2944. || pos.y.abs() > 416. || pos.z < 1376. {
        return route(point(2784., -304., 1816.));
    }
    if pos.z > 1740. && (pos.y > -254. || x >= 2688.) {
        if x < 2720. && pos.y > -254. {
            return route(point(2784., -144., 1816.));
        }
        if pos.y > -272. || x > 2824. {
            return aisle(point(2784., -304., 1816.));
        }
    }
    if pos.y < -224. && x > 1856. {
        return aisle(point(1808., -304., 1432.));
    }
    if x > 1650. && pos.y.abs() > 64. {
        return aisle(point(1808., 0., 1432.));
    }
    // Clear the steel posts at ±576, then line up with the 96-unit opening.
    let door_y = 32. + side * 44.;
    if x > 672. {
        return aisle(point(608., 0., 1432.));
    }
    if x < 260. && (pos.y - 32.).abs() >= 120. {
        return aisle(point(304., pos.y, 1432.));
    }
    if x > 332. || (x >= 212. && (pos.y - door_y).abs() > 28.) {
        return aisle(point(304., door_y, 1432.));
    }
    if x > 164. {
        return aisle(point(128., door_y, 1432.));
    }
    BotScenarioGoal {
        direct: true,
        ..goal
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Allies, Scenario};
    use super::*;

    fn bot(pos: Vec3) -> Actor {
        Actor {
            id: 0,
            team: Allies,
            pos,
            activate: false,
        }
    }

    #[test]
    fn both_approaches_descend_the_stairs_and_enter_through_the_offset_doors() {
        let scenario = Scenario::default();
        for (side, door_y) in [(-1., -12.), (1., 76.)] {
            let mut a = bot(Vec3::new(side * 2784., -144., 1816.));
            for (x, y, z) in [
                (2784., -304., 1816.),
                (1808., -304., 1432.),
                (1808., 0., 1432.),
                (608., 0., 1432.),
                (304., door_y, 1432.),
                (128., door_y, 1432.),
            ] {
                let leg = next_leg(a, scenario.goal(a, 1));
                assert!(leg.direct && !leg.activate);
                assert_eq!(leg.target, Vec3::new(side * x, y, z));
                a.pos = leg.target;
            }
            assert!(next_leg(a, scenario.goal(a, 1)).activate);
            let rail = route(HALL_FLOOR);
            for _ in 0..4 {
                a.pos = next_leg(a, rail).target;
            }
            assert_eq!(a.pos, Vec3::new(side * 2784., -304., 1816.));
            assert_eq!(next_leg(a, rail).target, HALL_FLOOR);
        }
    }

    #[test]
    fn hut_and_hall_approaches_clear_solid_walls_and_counters() {
        let mut a = bot(HUT_FLOOR + Vec3::new(-36., -232., 0.));
        for offset in [Vec3::new(-224., -184., 0.), -Vec3::X * 224., Vec3::ZERO] {
            a.pos = next_leg(a, route(HUT_FLOOR)).target;
            assert_eq!(a.pos, HUT_FLOOR + offset);
        }
        assert!(next_leg(a, Scenario::default().goal(a, 0)).activate);
        assert_eq!(
            (next_leg(a, route(OFFICE)).target - HUT_FLOOR).x.abs(),
            224.
        );
        a.pos = HALL_FLOOR + Vec3::X * 576.;
        for offset in [
            Vec3::new(416., -8., 0.),
            Vec3::new(416., -88., 0.),
            -Vec3::Y * 88.,
        ] {
            a.pos = next_leg(a, route(HALL_FLOOR)).target;
            assert_eq!(a.pos, HALL_FLOOR + offset);
        }
        assert_eq!(next_leg(a, route(HALL_FLOOR)).target, HALL_FLOOR);
        assert_eq!(
            next_leg(a, route(OFFICE)).target,
            HALL_FLOOR + Vec3::Y * 300.
        );
    }
}
