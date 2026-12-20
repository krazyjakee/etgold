//! Vehicle discovery, seat utility scoring, boarding, and passenger pickup coordination.

use etgold_physics::SeatRole;
use glam::{Vec2, Vec3};

use super::super::lifecycle::BotClass;
use super::super::path::BotTeam;
use super::{
    BotVehicleSnapshot, TRUCK_PICKUP_PAUSE_MS, TRUCK_PICKUP_RADIUS, WAITING_RIDE_MIN_GOAL_DIST,
    WAITING_RIDE_SEARCH_DIST, oriented_hull_surface_distance_for_bounds,
};
use crate::interest::EntityTeam;
use crate::vehicles::{VEHICLE_ENTER_RADIUS, VEHICLE_ENTER_REACH};

/// An ally this close to the hull surface (Quake units) is treated as boarding.
const RIDE_CLOSE_DIST: f32 = 128.0;

/// Closing speed (Quake units/sec) toward the hull that counts as heading for the vehicle.
const RIDE_HEADING_SPEED: f32 = 60.0;

/// Maximum horizontal vehicle speed (Quake units/sec) at which an infantry bot will attempt to
/// board a bot-driven passenger seat (bots on foot must not chase fast-moving vehicles off-road).
const BOT_PASSENGER_MAX_VEHICLE_SPEED: f32 = 100.0;

/// Maximum horizontal vehicle speed (Quake units/sec) at which an infantry bot outside enter reach
/// will run to mount a bot-driven gunner seat.
const BOT_GUNNER_MAX_VEHICLE_SPEED: f32 = 140.0;

/// Maximum horizontal speed (Quake units/sec) at which an infantry bot outside close range will
/// run to board a human-driven vehicle's passenger seat.
const HUMAN_PASSENGER_MAX_VEHICLE_SPEED: f32 = 160.0;

/// Decision to approach and board an eligible open seat on a friendly/neutral vehicle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleBoardDecision {
    /// Target vehicle entity number.
    pub vehicle_entity: i32,
    /// Open seat slot index to claim.
    pub seat_index: u8,
    /// Role of `seat_index`.
    pub role: SeatRole,
    /// World Z-up approach point on the oriented hull perimeter.
    pub approach_pos: Vec3,
    /// `true` when already inside oriented hull enter reach (`+activate` ready).
    pub in_enter_reach: bool,
    /// Relative utility score (`> 0.0`).
    pub score: f32,
}

/// Evaluates idle or partially-crewed friendly/neutral vehicles within `max_search_dist` and
/// picks the best open seat for a bot, strongly prioritizing co-crewing with human drivers or
/// gunners and never hijacking occupied human seats.
#[must_use]
pub fn select_vehicle_to_board(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    vehicles: &[BotVehicleSnapshot],
    max_search_dist: f32,
) -> Option<VehicleBoardDecision> {
    select_vehicle_to_board_iter(
        bot_origin,
        bot_team,
        bot_class,
        vehicles.iter(),
        max_search_dist,
    )
}

/// Same as [`select_vehicle_to_board`], evaluating only `vehicles[idx]` for `idx` in `indices`
/// without cloning [`BotVehicleSnapshot`] entries.
#[must_use]
pub fn select_vehicle_to_board_indexed(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    vehicles: &[BotVehicleSnapshot],
    indices: &[usize],
    max_search_dist: f32,
) -> Option<VehicleBoardDecision> {
    select_vehicle_to_board_iter(
        bot_origin,
        bot_team,
        bot_class,
        indices.iter().filter_map(|&idx| vehicles.get(idx)),
        max_search_dist,
    )
}

fn select_vehicle_to_board_iter<'a>(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    vehicles: impl IntoIterator<Item = &'a BotVehicleSnapshot>,
    max_search_dist: f32,
) -> Option<VehicleBoardDecision> {
    let my_team = bot_team.to_entity_team();
    if !matches!(my_team, EntityTeam::Axis | EntityTeam::Allies) {
        return None;
    }

    let mut best: Option<VehicleBoardDecision> = None;
    for v in vehicles {
        if v.move_state.destroyed || v.health <= 0 || v.incoming_hazard {
            continue;
        }
        // Skip critically damaged vehicles (Engineers should repair them first).
        if v.max_health > 0 && v.health * 100 < v.max_health * 30 {
            continue;
        }
        if v.team != EntityTeam::Neutral && v.team != my_team {
            continue;
        }
        let spec = &v.spec;
        let (surface_dist, closest_hull) = oriented_hull_surface_distance_for_bounds(
            bot_origin,
            v.move_state.origin,
            v.move_state.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
        );
        let center_dist = bot_origin.distance(v.move_state.origin);
        if surface_dist > max_search_dist {
            continue;
        }
        let in_enter_reach =
            surface_dist <= VEHICLE_ENTER_REACH || center_dist <= VEHICLE_ENTER_RADIUS;
        let horiz_speed = Vec2::new(v.move_state.velocity.x, v.move_state.velocity.y).length();

        // Pick the highest-value open seat in this vehicle (never an occupied seat).
        let open_seat = spec
            .seats
            .iter()
            .enumerate()
            .filter(|(idx, _)| v.seats.get(*idx).copied().flatten().is_none())
            .filter(|(_, seat)| {
                let human_driver = v.is_human_in_seat(0);
                match seat.role {
                    SeatRole::Passenger => {
                        if human_driver {
                            in_enter_reach
                                || horiz_speed <= HUMAN_PASSENGER_MAX_VEHICLE_SPEED
                                || surface_dist <= 320.0
                        } else {
                            // Only board a bot-driven vehicle as passenger when it is conveniently
                            // close and slow/stopped — never chase moving vehicles off-road.
                            surface_dist <= WAITING_RIDE_SEARCH_DIST
                                && (in_enter_reach
                                    || horiz_speed <= BOT_PASSENGER_MAX_VEHICLE_SPEED)
                        }
                    }
                    SeatRole::Gunner => {
                        human_driver
                            || in_enter_reach
                            || horiz_speed <= BOT_GUNNER_MAX_VEHICLE_SPEED
                    }
                    SeatRole::Driver | SeatRole::DriverGunner => true,
                }
            })
            .max_by(|(idx_a, seat_a), (idx_b, seat_b)| {
                let sa = seat_utility(v, *idx_a, seat_a.role, bot_class);
                let sb = seat_utility(v, *idx_b, seat_b.role, bot_class);
                sa.total_cmp(&sb)
            });
        let Some((seat_idx, seat_spec)) = open_seat else {
            continue;
        };
        let base_util = seat_utility(v, seat_idx, seat_spec.role, bot_class);
        if base_util <= 0.0 {
            continue;
        }
        let score = base_util - surface_dist * 0.08;
        if best.is_none_or(|prev| score > prev.score) {
            best = Some(VehicleBoardDecision {
                vehicle_entity: v.entity_num,
                seat_index: seat_spec.index,
                role: seat_spec.role,
                approach_pos: closest_hull,
                in_enter_reach,
                score,
            });
        }
    }
    best
}

fn seat_utility(
    v: &BotVehicleSnapshot,
    seat_idx: usize,
    role: SeatRole,
    bot_class: BotClass,
) -> f32 {
    let human_driver = v.is_human_in_seat(0);
    let human_gunner = v.has_human_gunner();
    let any_driver = v.seats.first().and_then(|s| *s).is_some();

    match role {
        SeatRole::DriverGunner => {
            let mut u = if v.is_tracked() { 115.0 } else { 105.0 };
            if human_gunner {
                // Human on mounted gunner seat waiting for a driver: high co-crew priority.
                u += 55.0;
            }
            if bot_class == BotClass::Engineer {
                u -= 10.0;
            }
            u
        }
        SeatRole::Gunner => {
            if !v.has_top_mg() && !v.has_main_cannon() {
                return 0.0;
            }
            let mut u = if human_driver {
                // Human driving an armed vehicle: eagerly hop on the mounted gun to cover.
                160.0
            } else if any_driver {
                95.0
            } else {
                // Don't sit alone in an exposed gunner seat of an unmanned vehicle.
                0.0
            };
            if bot_class == BotClass::Soldier {
                u += 10.0;
            }
            u
        }
        SeatRole::Driver => {
            let occupied_others = v.seats.iter().skip(1).flatten().count();
            let base = if v.is_tracked() { 95.0 } else { 85.0 };
            let mut u = base + occupied_others as f32 * 18.0;
            if v.has_human_crew() {
                u += 45.0;
            }
            u
        }
        SeatRole::Passenger => {
            if !any_driver || seat_idx == 0 {
                return 0.0;
            }
            // A crewed vehicle stopped with free seats is waiting for riders: favour it.
            let waiting = if v.is_waiting_for_passengers() {
                25.0
            } else {
                0.0
            };
            (if human_driver { 130.0 } else { 75.0 }) + waiting
        }
    }
}

/// Returns `true` if a bot-driven troop transport should briefly hold position to let nearby
/// unseated allies climb into open passenger seats.
#[must_use]
pub fn should_truck_pause_for_allies(
    vehicle: &BotVehicleSnapshot,
    nearby_ally_origins: &[Vec3],
    elapsed_pause_ms: u32,
) -> bool {
    if vehicle.has_main_cannon()
        || !vehicle.has_open_passenger_seat()
        || elapsed_pause_ms >= TRUCK_PICKUP_PAUSE_MS
        || vehicle.incoming_hazard
    {
        return false;
    }
    nearby_ally_origins.iter().any(|&ally| {
        let (surf, _) = oriented_hull_surface_distance_for_bounds(
            ally,
            vehicle.move_state.origin,
            vehicle.move_state.hull_angles,
            vehicle.spec.hull_mins,
            vehicle.spec.hull_maxs,
        );
        surf <= TRUCK_PICKUP_RADIUS
    })
}

/// Returns `true` if an unseated ally at `ally_origin` moving at `ally_velocity` is boarding or
/// walking toward `vehicle`, i.e. worth a waiting driver holding on for.
#[must_use]
pub fn ally_heading_for_vehicle(
    vehicle: &BotVehicleSnapshot,
    ally_origin: Vec3,
    ally_velocity: Vec3,
) -> bool {
    let (surf, closest) = oriented_hull_surface_distance_for_bounds(
        ally_origin,
        vehicle.move_state.origin,
        vehicle.move_state.hull_angles,
        vehicle.spec.hull_mins,
        vehicle.spec.hull_maxs,
    );
    if surf <= RIDE_CLOSE_DIST {
        return true;
    }
    let to_hull = Vec2::new(closest.x - ally_origin.x, closest.y - ally_origin.y);
    let len = to_hull.length();
    if len < 1e-3 {
        return true;
    }
    Vec2::new(ally_velocity.x, ally_velocity.y).dot(to_hull / len) >= RIDE_HEADING_SPEED
}

/// Picks a nearby friendly vehicle that is waiting for passengers
/// ([`BotVehicleSnapshot::is_waiting_for_passengers`]) as a ride for an infantry bot whose travel
/// goal is far enough away. `skip_vehicle` excludes a vehicle the bot just bailed out of.
#[must_use]
pub fn select_waiting_ride(
    bot_origin: Vec3,
    bot_team: BotTeam,
    travel_goal: Vec3,
    vehicles: &[BotVehicleSnapshot],
    skip_vehicle: Option<i32>,
) -> Option<VehicleBoardDecision> {
    select_waiting_ride_iter(
        bot_origin,
        bot_team,
        travel_goal,
        vehicles.iter(),
        skip_vehicle,
    )
}

/// Same as [`select_waiting_ride`], evaluating only `vehicles[idx]` for `idx` in `indices`
/// without cloning [`BotVehicleSnapshot`] entries.
#[must_use]
pub fn select_waiting_ride_indexed(
    bot_origin: Vec3,
    bot_team: BotTeam,
    travel_goal: Vec3,
    vehicles: &[BotVehicleSnapshot],
    indices: &[usize],
    skip_vehicle: Option<i32>,
) -> Option<VehicleBoardDecision> {
    select_waiting_ride_iter(
        bot_origin,
        bot_team,
        travel_goal,
        indices.iter().filter_map(|&idx| vehicles.get(idx)),
        skip_vehicle,
    )
}

fn select_waiting_ride_iter<'a>(
    bot_origin: Vec3,
    bot_team: BotTeam,
    travel_goal: Vec3,
    vehicles: impl IntoIterator<Item = &'a BotVehicleSnapshot>,
    skip_vehicle: Option<i32>,
) -> Option<VehicleBoardDecision> {
    let my_team = bot_team.to_entity_team();
    if !matches!(my_team, EntityTeam::Axis | EntityTeam::Allies)
        || bot_origin.distance(travel_goal) < WAITING_RIDE_MIN_GOAL_DIST
    {
        return None;
    }
    let mut best: Option<VehicleBoardDecision> = None;
    for v in vehicles {
        if skip_vehicle == Some(v.entity_num)
            || (v.team != EntityTeam::Neutral && v.team != my_team)
            || !v.is_waiting_for_passengers()
            || (v.max_health > 0 && v.health * 100 < v.max_health * 30)
        {
            continue;
        }
        let spec = &v.spec;
        let (surface_dist, closest_hull) = oriented_hull_surface_distance_for_bounds(
            bot_origin,
            v.move_state.origin,
            v.move_state.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
        );
        if surface_dist > WAITING_RIDE_SEARCH_DIST {
            continue;
        }
        let open_passenger = spec.seats.iter().enumerate().find(|(idx, s)| {
            s.role == SeatRole::Passenger && v.seats.get(*idx).copied().flatten().is_none()
        });
        let Some((_, seat)) = open_passenger else {
            continue;
        };
        let center_dist = bot_origin.distance(v.move_state.origin);
        let in_enter_reach =
            surface_dist <= VEHICLE_ENTER_REACH || center_dist <= VEHICLE_ENTER_RADIUS;
        let score = 100.0 - surface_dist * 0.08;
        if best.is_none_or(|prev| score > prev.score) {
            best = Some(VehicleBoardDecision {
                vehicle_entity: v.entity_num,
                seat_index: seat.index,
                role: SeatRole::Passenger,
                approach_pos: closest_hull,
                in_enter_reach,
                score,
            });
        }
    }
    best
}
