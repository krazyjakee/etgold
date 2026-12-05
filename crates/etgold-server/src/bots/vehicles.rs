//! Multi-crew vehicle AI for native `etgold-server` bots (#160): Tank & Transport Truck
//! discovery, boarding, human co-crewing, `bg_vmove` driving with road-preferred pathing and
//! reverse-turn unstuck, main cannon / top MG gunning, infantry anti-armor weapon bias, oriented
//! hull-perimeter Engineer repair, and survival bailout.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

use std::sync::Arc;

use etgold_net::{UserCmd, buttons};
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_BINOCULARS, WP_DYNAMITE, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE,
    WP_LANDMINE, WP_M7, WP_PANZERFAUST, WP_SATCHEL, WP_SMOKE_MARKER,
};
use etgold_physics::{
    DynamicVehicleSpec, OrientedBox, SeatRole, VehicleClass, VehicleDefId, VehicleMoveInput,
    VehicleMoveState, VehicleType, shortest_deg_delta, vehicle_cannon_muzzle_with_spec,
    vehicle_seat_world_transform_with_spec, vehicle_spec, vehicle_top_mg_muzzle_with_spec,
};
use glam::{Vec2, Vec3};

use super::lifecycle::BotClass;
use super::locomotion::{BotDifficulty, look_angles_to};
use super::path::{AreaCostWeights, BotTeam, PathFilter};
use crate::interest::EntityTeam;
use crate::vehicles::{VEHICLE_ENTER_RADIUS, VEHICLE_ENTER_REACH, VEHICLE_REPAIR_REACH};

/// Minimum hull clearance radius (Quake units) for Tank navmesh routing.
pub const TANK_NAV_CLEARANCE: f32 = 92.0;

/// Minimum hull clearance radius (Quake units) for Transport Truck navmesh routing.
pub const TRUCK_NAV_CLEARANCE: f32 = 76.0;

/// Maximum duration (ms) a bot Transport Truck driver pauses to let nearby allies board.
pub const TRUCK_PICKUP_PAUSE_MS: u32 = 3_500;

/// Radius (Quake units) within which an unseated ally triggers a brief Transport Truck pickup
/// pause.
pub const TRUCK_PICKUP_RADIUS: f32 = 280.0;

/// Standoff distance (Quake units) at which a Transport Truck halts near cover to dismount
/// infantry passengers outside the immediate capture-point crossfire.
pub const TRUCK_DISMOUNT_DIST: f32 = 460.0;

/// Minimum Tank hull-down standoff distance (Quake units) from a contested sector objective.
pub const TANK_STANDOFF_MIN: f32 = 480.0;

/// Maximum Tank hull-down standoff distance (Quake units) from a contested sector objective.
pub const TANK_STANDOFF_MAX: f32 = 960.0;

/// Top-MG heat level (`0..=255`) at which a bot gunner eases off the trigger to avoid overheat
/// lockout.
pub const TOP_MG_HEAT_STOP: u8 = 200;

/// Top-MG heat level (`0..=255`) below which a cooling bot gunner resumes burst fire.
pub const TOP_MG_HEAT_RESUME: u8 = 125;

/// Stalled driving duration (ms) before initiating a reverse-turn unstuck maneuver.
pub const VEHICLE_STUCK_TRIGGER_MS: u32 = 900;

/// Duration (ms) of one reverse-turn unstuck backing maneuver.
pub const VEHICLE_REVERSE_MANEUVER_MS: u32 = 1_100;

/// Immobilized duration (ms) after which a bot crew bails out to continue on foot.
pub const VEHICLE_IMMOBILIZED_BAILOUT_MS: u32 = 5_000;

/// Hull displacement (Quake units) from the immobilization anchor that counts as real progress.
/// Measured from an anchor, not frame to frame: suspension bob and reverse-turn unstuck rocking
/// keep a pinned hull moving a few units every tick, which used to reset the bail-out timer.
pub const VEHICLE_IMMOBILIZED_PROGRESS_EPS: f32 = 64.0;

/// Health percentage (`0..=100`) at or below which bot crew bails out before hull explosion.
pub const VEHICLE_CRITICAL_HEALTH_PCT: i32 = 15;

/// Forward speed (Quake units/sec) at which wheeled `bg_vmove` steering reaches full authority
/// (`FULL_STEER_SPEED` in `etgold_physics` `vehicle/chassis.rs`). Below it the yaw rate scales
/// with speed, so the tightest circle a wheeled hull can drive is this over its turn rate.
pub const WHEELED_FULL_STEER_SPEED: f32 = 120.0;

/// Active-driving time (ms) over which a bot driver must make progress toward its goal (#179).
pub const VEHICLE_PROGRESS_WINDOW_MS: u32 = 8_000;

/// Decrease in distance to the final goal (Quake units) that counts as progress in one window.
pub const VEHICLE_PROGRESS_GOAL_EPS: f32 = 192.0;

/// Minimum net hull displacement (Quake units) across one window that counts as progress even
/// when the goal distance doesn't shrink (winding roads). Orbiting a waypoint never gets this
/// far from where the window started.
pub const VEHICLE_PROGRESS_MIN_DISPLACEMENT: f32 = 640.0;

/// Net displacement must also be at least this fraction of the distance actually driven in the
/// window: a fast orbit covers a lot of ground without going anywhere.
const VEHICLE_PROGRESS_DISPLACEMENT_RATIO: f32 = 0.35;

/// Consecutive no-progress windows after which a bot driver abandons the vehicle (each earlier
/// window requests a fresh path instead).
pub const VEHICLE_NO_PROGRESS_ABANDON_STRIKES: u8 = 3;

/// Longest reverse turnaround (ms) used to bring a waypoint out of the minimum turning circle.
const VEHICLE_TURNAROUND_MAX_MS: u32 = 2_500;

/// A reverse turnaround ends once the waypoint's forward arc radius exceeds the minimum turning
/// radius by this factor (hysteresis against forward/reverse chatter).
const VEHICLE_TURNAROUND_EXIT_MARGIN: f32 = 1.35;

/// Fraction of the turning-circle speed limit a bot driver aims for, leaving room for the
/// wheels to slew to full lock.
const VEHICLE_TURN_SPEED_MARGIN: f32 = 0.85;

/// Lowest speed limit (Quake units/sec) the turning-circle governor ever imposes.
const VEHICLE_TURN_SPEED_FLOOR: f32 = 90.0;

/// For the first part of a pickup pause every nearby ally counts (bots need a tactical tick to
/// decide to ride); after that only allies close to or heading for the vehicle keep it waiting.
pub const TRUCK_PICKUP_GRACE_MS: u32 = 1_200;

/// Pickup-pause time (ms) at which a still-waiting bot driver sounds the horn a second time.
pub const TRUCK_PICKUP_REHONK_MS: u32 = 2_000;

/// Distance (Quake units) a bot driver must cover after a pickup pause before it pauses again.
pub const TRUCK_PICKUP_REARM_DIST: f32 = 1_500.0;

/// An ally this close to the hull surface (Quake units) is treated as boarding.
const RIDE_CLOSE_DIST: f32 = 128.0;

/// Closing speed (Quake units/sec) toward the hull that counts as heading for the vehicle.
const RIDE_HEADING_SPEED: f32 = 60.0;

/// Crewed vehicles slower than this (Quake units/sec) count as waiting for passengers.
pub const WAITING_VEHICLE_MAX_SPEED: f32 = 50.0;

/// Infantry bots only take a ride on a waiting vehicle when their travel goal is at least this
/// far away (Quake units).
pub const WAITING_RIDE_MIN_GOAL_DIST: f32 = 1_200.0;

/// Hull-surface distance (Quake units) within which infantry bots notice a waiting vehicle.
pub const WAITING_RIDE_SEARCH_DIST: f32 = TRUCK_PICKUP_RADIUS + 120.0;

/// Occupant descriptor for one seat in a [`BotVehicleSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VehicleSeatOccupant {
    /// Server client slot index.
    pub client_num: i32,
    /// `true` for a human player (bots co-crew with humans and never hijack human seats).
    pub is_human: bool,
}

/// Read-only snapshot of one live drivable vehicle evaluated by bot AI.
#[derive(Debug, Clone, PartialEq)]
pub struct BotVehicleSnapshot {
    /// Server entity number (`VEHICLE_ENTITY_BASE..`).
    pub entity_num: i32,
    /// Legacy archetype (`Tank` or `TransportTruck`; class fallback for custom vehicles).
    pub vehicle_type: VehicleType,
    /// Stable data-driven vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub def_id: VehicleDefId,
    /// Runtime specification driving hull bounds, seats, weapons, and tracked/wheeled AI.
    pub spec: Arc<DynamicVehicleSpec>,
    /// Current team ownership (`Neutral`, `Axis`, or `Allies`).
    pub team: EntityTeam,
    /// Deterministic `bg_vmove` kinematic state in Z-up Quake units.
    pub move_state: VehicleMoveState,
    /// Current hull HP.
    pub health: i32,
    /// Maximum hull HP.
    pub max_health: i32,
    /// Seat occupancy table aligned with `spec.seats`.
    pub seats: Vec<Option<VehicleSeatOccupant>>,
    /// `true` when main cannon reload cooldown has elapsed.
    pub main_cannon_ready: bool,
    /// Current mounted top-MG heat (`0..=255`).
    pub top_mg_heat: u8,
    /// `true` while the mounted top MG is in overheat lockout.
    pub top_mg_overheated: bool,
    /// `true` when an incoming airstrike, artillery barrage, or satchel charge threatens the hull.
    pub incoming_hazard: bool,
}

impl BotVehicleSnapshot {
    /// Drivetrain mobility class (`Tracked` or `Wheeled`).
    #[must_use]
    pub fn vehicle_class(&self) -> VehicleClass {
        self.spec.class
    }

    /// Returns `true` for tracked neutral-steer vehicles.
    #[must_use]
    pub fn is_tracked(&self) -> bool {
        self.spec.class.is_tracked()
    }

    /// Returns `true` when this vehicle carries a main cannon weapon.
    #[must_use]
    pub fn has_main_cannon(&self) -> bool {
        self.spec.main_cannon_damage > 0
    }

    /// Returns `true` when this vehicle carries a mounted top MG weapon.
    #[must_use]
    pub fn has_top_mg(&self) -> bool {
        self.spec.top_mg_damage > 0
    }

    /// Returns `true` when small-arms bullet damage cannot harm this hull.
    #[must_use]
    pub fn is_armored_against_small_arms(&self) -> bool {
        self.spec.damage_multipliers.bullet <= 0.0
    }

    /// Returns `true` if any seat in this vehicle is currently occupied by a human player.
    #[must_use]
    pub fn has_human_crew(&self) -> bool {
        self.seats.iter().any(|s| s.is_some_and(|occ| occ.is_human))
    }

    /// Returns `true` if seat `seat_idx` is occupied by a human player.
    #[must_use]
    pub fn is_human_in_seat(&self, seat_idx: usize) -> bool {
        self.seats
            .get(seat_idx)
            .and_then(|s| *s)
            .is_some_and(|occ| occ.is_human)
    }

    /// Returns `true` if any dedicated `SeatRole::Gunner` seat is currently occupied by a human.
    #[must_use]
    pub fn has_human_gunner(&self) -> bool {
        self.spec
            .seats
            .iter()
            .enumerate()
            .any(|(idx, s)| s.role == SeatRole::Gunner && self.is_human_in_seat(idx))
    }

    /// Returns `true` if this vehicle defines at least one `SeatRole::Passenger` seat.
    #[must_use]
    pub fn has_passenger_seats(&self) -> bool {
        self.spec
            .seats
            .iter()
            .any(|s| s.role == SeatRole::Passenger)
    }

    /// Returns `true` if at least one passenger seat is currently open.
    #[must_use]
    pub fn has_open_passenger_seat(&self) -> bool {
        self.spec.seats.iter().enumerate().any(|(idx, s)| {
            s.role == SeatRole::Passenger && self.seats.get(idx).copied().flatten().is_none()
        })
    }

    /// Returns `true` when someone holds the driver seat, the hull is (nearly) stopped and a
    /// passenger seat is open: a ride infantry can climb into (#180).
    #[must_use]
    pub fn is_waiting_for_passengers(&self) -> bool {
        let horizontal_speed =
            Vec2::new(self.move_state.velocity.x, self.move_state.velocity.y).length();
        !self.move_state.destroyed
            && self.health > 0
            && !self.incoming_hazard
            && self.seats.first().copied().flatten().is_some()
            && horizontal_speed < WAITING_VEHICLE_MAX_SPEED
            && self.has_open_passenger_seat()
    }

    /// Hull health fraction in `0.0..=1.0`.
    #[must_use]
    pub fn health_fraction(&self) -> f32 {
        if self.max_health <= 0 {
            return 0.0;
        }
        (self.health.max(0) as f32 / self.max_health as f32).clamp(0.0, 1.0)
    }
}

/// Computes the shortest distance from `point` to a vehicle's oriented collision hull surface
/// (`#137`) and the closest point on that hull surface, both in native Z-up Quake units.
#[must_use]
pub fn oriented_hull_surface_distance(
    point: Vec3,
    vehicle_origin: Vec3,
    hull_angles_deg: Vec3,
    vehicle_type: VehicleType,
) -> (f32, Vec3) {
    let spec = vehicle_spec(vehicle_type);
    oriented_hull_surface_distance_for_bounds(
        point,
        vehicle_origin,
        hull_angles_deg,
        spec.hull_mins,
        spec.hull_maxs,
    )
}

/// Computes the shortest distance from `point` to any data-driven vehicle's oriented collision
/// hull surface and the closest point on that hull surface in native Z-up Quake units.
#[must_use]
pub fn oriented_hull_surface_distance_with_spec(
    point: Vec3,
    vehicle_origin: Vec3,
    hull_angles_deg: Vec3,
    spec: &DynamicVehicleSpec,
) -> (f32, Vec3) {
    oriented_hull_surface_distance_for_bounds(
        point,
        vehicle_origin,
        hull_angles_deg,
        spec.hull_mins,
        spec.hull_maxs,
    )
}

fn oriented_hull_surface_distance_for_bounds(
    point: Vec3,
    vehicle_origin: Vec3,
    hull_angles_deg: Vec3,
    hull_mins: Vec3,
    hull_maxs: Vec3,
) -> (f32, Vec3) {
    let Some(obb) = OrientedBox::new(vehicle_origin, hull_angles_deg, hull_mins, hull_maxs) else {
        return (point.distance(vehicle_origin), vehicle_origin);
    };
    let rel = point - obb.center;
    let lx = rel
        .dot(obb.axes[0])
        .clamp(-obb.half_extents.x, obb.half_extents.x);
    let ly = rel
        .dot(obb.axes[1])
        .clamp(-obb.half_extents.y, obb.half_extents.y);
    let lz = rel
        .dot(obb.axes[2])
        .clamp(-obb.half_extents.z, obb.half_extents.z);
    let closest = obb.center + obb.axes[0] * lx + obb.axes[1] * ly + obb.axes[2] * lz;
    (point.distance(closest), closest)
}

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
/// gunners and never hijacking occupied human seats (#160).
#[must_use]
pub fn select_vehicle_to_board(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    vehicles: &[BotVehicleSnapshot],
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

        // Pick the highest-value open seat in this vehicle (never an occupied seat).
        let open_seat = spec
            .seats
            .iter()
            .enumerate()
            .filter(|(idx, _)| v.seats.get(*idx).copied().flatten().is_none())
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
            // A crewed vehicle stopped with free seats is waiting for riders: favour it (#180).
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
/// unseated allies climb into open passenger seats (#160).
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
/// walking toward `vehicle`, i.e. worth a waiting driver holding on for (#180).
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
/// goal is far enough away (#180). `skip_vehicle` excludes a vehicle the bot just bailed out of.
#[must_use]
pub fn select_waiting_ride(
    bot_origin: Vec3,
    bot_team: BotTeam,
    travel_goal: Vec3,
    vehicles: &[BotVehicleSnapshot],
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

/// Tightest radius (Quake units) a hull can turn on while driving forward at `speed`, from the
/// `bg_vmove` steering model: wheeled yaw rate scales with speed below
/// [`WHEELED_FULL_STEER_SPEED`] (so the radius never drops below that over the turn rate);
/// tracked hulls turn at a fixed rate and can pivot in place. `INFINITY` if it can't steer.
#[must_use]
pub fn vehicle_turn_radius_at_speed(spec: &DynamicVehicleSpec, speed: f32) -> f32 {
    let omega = spec.turn_rate_deg_per_sec.to_radians();
    if !omega.is_finite() || omega <= 1e-3 {
        return f32::INFINITY;
    }
    let speed = if speed.is_finite() { speed.abs() } else { 0.0 };
    if spec.tracked {
        speed / omega
    } else {
        speed.max(WHEELED_FULL_STEER_SPEED) / omega
    }
}

/// Radius (Quake units) of the forward arc that leaves `origin` along `hull_yaw_deg` and passes
/// through `target` (horizontal plane): `d / (2 sin bearing)`. A hull whose turning radius is
/// larger than this can't reach `target` without circling it. `INFINITY` straight ahead/behind.
#[must_use]
pub fn forward_arc_radius_to(origin: Vec3, hull_yaw_deg: f32, target: Vec3) -> f32 {
    let to = Vec2::new(target.x - origin.x, target.y - origin.y);
    let dist_sq = to.length_squared();
    if !dist_sq.is_finite() || dist_sq < 1e-6 {
        return f32::INFINITY;
    }
    let yaw = hull_yaw_deg.to_radians();
    let fwd = Vec2::new(yaw.cos(), yaw.sin());
    // `|fwd x to| = d * |sin(bearing)|`.
    let lateral = fwd.perp_dot(to).abs();
    if lateral < 1e-3 {
        return f32::INFINITY;
    }
    dist_sq / (2.0 * lateral)
}

/// Returns `true` if `waypoint` lies inside the vehicle's minimum turning circle: no forward arc
/// it can steer reaches it, so pure pursuit would orbit it forever (#179). Always `false` for
/// tracked hulls, which pivot in place.
#[must_use]
pub fn waypoint_inside_min_turn_circle(vehicle: &BotVehicleSnapshot, waypoint: Vec3) -> bool {
    let min_radius = vehicle_turn_radius_at_speed(&vehicle.spec, 0.0);
    let arc_radius = forward_arc_radius_to(
        vehicle.move_state.origin,
        vehicle.move_state.hull_angles.y,
        waypoint,
    );
    min_radius.is_finite() && arc_radius < min_radius
}

/// Road-preferred, wide-clearance [`PathFilter`] for ground vehicle navigation over `EgwNavMesh`
/// (`NAV_AREA_ROAD_VEHICLE` preferred, ladders/crouch/drops/doorways excluded).
#[must_use]
pub fn vehicle_path_filter(team: BotTeam, vehicle_type: VehicleType) -> PathFilter {
    let clearance = match vehicle_type {
        VehicleType::Tank => TANK_NAV_CLEARANCE,
        VehicleType::TransportTruck => TRUCK_NAV_CLEARANCE,
    };
    vehicle_path_filter_with_clearance(team, clearance)
}

/// Road-preferred [`PathFilter`] derived from any data-driven [`DynamicVehicleSpec`]'s hull width
/// and tracked/wheeled class (#168).
#[must_use]
pub fn vehicle_path_filter_for_spec(team: BotTeam, spec: &DynamicVehicleSpec) -> PathFilter {
    let clearance = match spec.legacy_vehicle_type {
        Some(VehicleType::Tank) => TANK_NAV_CLEARANCE,
        Some(VehicleType::TransportTruck) => TRUCK_NAV_CLEARANCE,
        None => {
            let half_width = spec.hull_mins.y.abs().max(spec.hull_maxs.y.abs());
            let class_floor = if spec.class.is_tracked() {
                TANK_NAV_CLEARANCE
            } else {
                TRUCK_NAV_CLEARANCE
            };
            (half_width + 18.0).clamp(48.0, class_floor.max(half_width + 18.0))
        }
    };
    vehicle_path_filter_with_clearance(team, clearance)
}

fn vehicle_path_filter_with_clearance(team: BotTeam, clearance: f32) -> PathFilter {
    let mut filter = PathFilter::vehicle(team, clearance);
    filter.costs = AreaCostWeights {
        road_vehicle: 0.65,
        walkable: 1.35,
        ..AreaCostWeights::default()
    };
    filter
}

/// Persistent per-vehicle driver state tracking unstuck reverse-turn maneuvers and truck pickup
/// pauses.
#[derive(Debug, Clone, Default)]
pub struct VehicleDriverState {
    last_progress_pos: Option<Vec3>,
    stalled_ms: u32,
    reverse_remaining_ms: u32,
    reverse_steer_sign: i8,
    pickup_pause_ms: u32,
    /// `true` while the previous tick was a passenger pickup pause.
    pickup_pausing: bool,
    /// Where the last pickup pause ended; no new pause until the hull is
    /// [`TRUCK_PICKUP_REARM_DIST`] away from it.
    pickup_done_pos: Option<Vec3>,
    /// Remaining reverse turnaround (ms) for a waypoint inside the minimum turning circle.
    turnaround_ms: u32,
    /// Hull position at the start of the current progress window (#179).
    progress_anchor: Option<Vec3>,
    /// Distance to the final goal at the start of the current progress window.
    progress_goal_dist: f32,
    /// Horizontal distance driven in the current progress window.
    progress_path_len: f32,
    /// Hull position on the previous tracked tick.
    progress_last_pos: Option<Vec3>,
    /// Active-driving time accumulated in the current progress window.
    progress_ms: u32,
    /// Consecutive progress windows that ended without progress.
    no_progress_strikes: u8,
    /// Set once [`VEHICLE_NO_PROGRESS_ABANDON_STRIKES`] windows in a row made no progress.
    abandon: bool,
}

impl VehicleDriverState {
    /// Creates a fresh [`VehicleDriverState`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            last_progress_pos: None,
            stalled_ms: 0,
            reverse_remaining_ms: 0,
            reverse_steer_sign: 1,
            pickup_pause_ms: 0,
            pickup_pausing: false,
            pickup_done_pos: None,
            turnaround_ms: 0,
            progress_anchor: None,
            progress_goal_dist: 0.0,
            progress_path_len: 0.0,
            progress_last_pos: None,
            progress_ms: 0,
            no_progress_strikes: 0,
            abandon: false,
        }
    }

    /// Resets transient stall and pause timers (e.g. when entering a new vehicle).
    pub fn reset(&mut self) {
        self.last_progress_pos = None;
        self.stalled_ms = 0;
        self.reverse_remaining_ms = 0;
        self.pickup_pause_ms = 0;
        self.pickup_pausing = false;
        self.pickup_done_pos = None;
        self.turnaround_ms = 0;
        self.progress_anchor = None;
        self.progress_goal_dist = 0.0;
        self.progress_path_len = 0.0;
        self.progress_last_pos = None;
        self.progress_ms = 0;
        self.no_progress_strikes = 0;
        self.abandon = false;
    }

    /// Consecutive progress windows that ended without getting closer to the goal.
    #[must_use]
    pub const fn no_progress_strikes(&self) -> u8 {
        self.no_progress_strikes
    }

    /// `true` once the driver made no progress for [`VEHICLE_NO_PROGRESS_ABANDON_STRIKES`]
    /// windows in a row: the vehicle can't get there, so the bot should continue on foot.
    #[must_use]
    pub const fn abandon_requested(&self) -> bool {
        self.abandon
    }

    fn start_progress_window(&mut self, origin: Vec3, dist_to_goal: f32) {
        self.progress_anchor = Some(origin);
        self.progress_goal_dist = dist_to_goal;
        self.progress_path_len = 0.0;
        self.progress_last_pos = Some(origin);
        self.progress_ms = 0;
    }

    /// Accounts one tick of active driving. Returns `true` when a progress window just closed
    /// with neither the goal distance shrinking nor the hull getting anywhere (orbiting a
    /// waypoint, see-sawing between goals, grinding along a wall).
    fn track_progress(&mut self, origin: Vec3, dist_to_goal: f32, dt_ms: u32) -> bool {
        let Some(anchor) = self.progress_anchor else {
            self.start_progress_window(origin, dist_to_goal);
            return false;
        };
        if let Some(last) = self.progress_last_pos {
            self.progress_path_len += Vec2::new(origin.x - last.x, origin.y - last.y).length();
        }
        self.progress_last_pos = Some(origin);
        self.progress_ms = self.progress_ms.saturating_add(dt_ms);
        if self.progress_ms < VEHICLE_PROGRESS_WINDOW_MS {
            return false;
        }
        let displacement = Vec2::new(origin.x - anchor.x, origin.y - anchor.y).length();
        let ratio_floor = self.progress_path_len * VEHICLE_PROGRESS_DISPLACEMENT_RATIO;
        let min_displacement = VEHICLE_PROGRESS_MIN_DISPLACEMENT.max(ratio_floor);
        let progressed = self.progress_goal_dist - dist_to_goal >= VEHICLE_PROGRESS_GOAL_EPS
            || displacement >= min_displacement;
        self.start_progress_window(origin, dist_to_goal);
        if progressed {
            self.no_progress_strikes = 0;
            return false;
        }
        self.no_progress_strikes = self.no_progress_strikes.saturating_add(1);
        if self.no_progress_strikes >= VEHICLE_NO_PROGRESS_ABANDON_STRIKES {
            self.abandon = true;
        }
        true
    }

    /// Remaining reverse-turn unstuck duration in milliseconds (`0` when driving normally).
    #[must_use]
    pub const fn reverse_remaining_ms(&self) -> u32 {
        self.reverse_remaining_ms
    }

    /// Accumulated stalled time in milliseconds.
    #[must_use]
    pub const fn stalled_ms(&self) -> u32 {
        self.stalled_ms
    }
}

/// Synthesized per-tick driving outputs for a bot in seat 0 (`Driver` or `DriverGunner`).
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleDriveOutput {
    /// Protocol 84 [`UserCmd`] carrying `forward_move`, `right_move`, `up_move`, and aim angles.
    pub cmd: UserCmd,
    /// Equivalent [`VehicleMoveInput`] for direct `bg_vmove` simulation or unit tests.
    pub vmove_input: VehicleMoveInput,
    /// `true` while executing a reverse-turn unstuck maneuver.
    pub reversing_unstuck: bool,
    /// `true` while parked at Tank hull-down standoff or Transport Truck passenger pickup pause.
    pub holding_position: bool,
    /// `true` when a Transport Truck reached frontline cover and passengers should dismount.
    pub dismount_passengers: bool,
    /// `true` while reversing to bring a waypoint inside the minimum turning circle back into
    /// reach (#179).
    pub turning_around: bool,
    /// `true` on the tick a progress window closed without progress: the caller should drop
    /// the current path and plan a fresh one (#179).
    pub replan_requested: bool,
    /// `true` when the driver sounds the horn (`+attack` from an unarmed driver seat) to call
    /// nearby allies aboard during a pickup pause (#180).
    pub sound_horn: bool,
}

/// Synthesizes physics-true `bg_vmove` throttle, steering, braking, slope-aware climb control,
/// Tank standoff holding, Transport Truck ferry/dismount, and reverse-turn unstuck inputs (#160).
///
/// `nearby_allies` holds `(origin, velocity)` of unseated living teammates around the vehicle.
/// Steering respects the hull's turning circle (#179): the driver slows so the waypoint stays
/// reachable, reverses out when it sits inside the minimum turning circle, and reports a replan
/// when a whole progress window passes without getting closer to `final_goal`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn step_vehicle_driver(
    state: &mut VehicleDriverState,
    vehicle: &BotVehicleSnapshot,
    server_time_ms: i32,
    dt_ms: u32,
    next_waypoint: Vec3,
    final_goal: Vec3,
    enemy_visible: bool,
    nearby_allies: &[(Vec3, Vec3)],
    desired_aim_angles: Vec3,
    fire_main_cannon: bool,
) -> VehicleDriveOutput {
    let spec = &vehicle.spec;
    let origin = vehicle.move_state.origin;
    let hull_yaw = vehicle.move_state.hull_angles.y;
    let dist_to_goal = Vec2::new(final_goal.x - origin.x, final_goal.y - origin.y).length();

    let mut forward_move: i8 = 0;
    let mut right_move: i8 = 0;
    let mut up_move: i8 = 0;
    let mut holding_position = false;
    let mut dismount_passengers = false;
    let mut reversing_unstuck = false;
    let mut turning_around = false;
    let mut replan_requested = false;
    let mut sound_horn = false;

    // 1. Troop transport pickup pause for nearby unseated allies (#180). Once the grace period
    //    is over only allies boarding or walking toward the hull keep it waiting; after a pause
    //    the driver must cover some ground before it stops again.
    if let Some(done_at) = state.pickup_done_pos {
        let since_pause = Vec2::new(origin.x - done_at.x, origin.y - done_at.y).length();
        if since_pause >= TRUCK_PICKUP_REARM_DIST {
            state.pickup_done_pos = None;
            state.pickup_pause_ms = 0;
        }
    }
    let pickup_allowed = state.pickup_done_pos.is_none()
        && !enemy_visible
        && dist_to_goal > TRUCK_DISMOUNT_DIST + TRUCK_PICKUP_RADIUS;
    let in_grace = state.pickup_pause_ms < TRUCK_PICKUP_GRACE_MS;
    let riders: Vec<Vec3> = if pickup_allowed {
        nearby_allies
            .iter()
            .filter(|(o, v)| in_grace || ally_heading_for_vehicle(vehicle, *o, *v))
            .map(|(o, _)| *o)
            .collect()
    } else {
        Vec::new()
    };
    let pausing =
        pickup_allowed && should_truck_pause_for_allies(vehicle, &riders, state.pickup_pause_ms);
    if !pausing && state.pickup_pausing {
        state.pickup_pausing = false;
        state.pickup_done_pos = Some(origin);
    }

    if pausing {
        let prev_ms = state.pickup_pause_ms;
        state.pickup_pause_ms = prev_ms.saturating_add(dt_ms);
        state.pickup_pausing = true;
        // Only an unarmed driver seat honks on `+attack` (an armed one would fire).
        let driver_role = spec.seats.first().map(|s| s.role);
        let unarmed_driver = driver_role == Some(SeatRole::Driver);
        let rehonk =
            prev_ms < TRUCK_PICKUP_REHONK_MS && state.pickup_pause_ms >= TRUCK_PICKUP_REHONK_MS;
        sound_horn = unarmed_driver && (prev_ms == 0 || rehonk);
        up_move = -127;
        holding_position = true;
    } else if !vehicle.has_main_cannon()
        && vehicle.has_passenger_seats()
        && dist_to_goal <= TRUCK_DISMOUNT_DIST
    {
        // Frontline cover drop-off: brake smoothly and dismount squad passengers.
        up_move = -127;
        holding_position = true;
        dismount_passengers = true;
    } else if (vehicle.has_main_cannon() || (vehicle.is_tracked() && vehicle.has_top_mg()))
        && enemy_visible
        && (TANK_STANDOFF_MIN..=TANK_STANDOFF_MAX).contains(&dist_to_goal)
    {
        // Combat armor hull-down standoff: hold range and present frontal armor (tracked only).
        // When the main cannon has limited horizontal traverse, pivot the hull toward the enemy
        // rather than the objective so flankers stay inside the gun arc.
        let has_limited_cannon = spec
            .seats
            .first()
            .is_some_and(|s| s.yaw_min_deg.is_some() && s.yaw_max_deg.is_some());
        let face_yaw = if has_limited_cannon {
            desired_aim_angles.y
        } else {
            let to_goal = Vec2::new(final_goal.x - origin.x, final_goal.y - origin.y);
            to_goal.y.atan2(to_goal.x).to_degrees()
        };
        let yaw_err = shortest_deg_delta(hull_yaw, face_yaw);
        if spec.tracked && yaw_err.abs() > 14.0 {
            right_move = if yaw_err > 0.0 { -127 } else { 127 };
        } else {
            up_move = -127;
        }
        holding_position = true;
    } else {
        // 2. Active navigation: track forward progress and trigger reverse-turn unstuck on stall.
        let moved = state.last_progress_pos.map_or(f32::INFINITY, |prev| {
            Vec2::new(origin.x - prev.x, origin.y - prev.y).length()
        });
        if moved >= 18.0 {
            state.last_progress_pos = Some(origin);
            state.stalled_ms = 0;
        } else if state.reverse_remaining_ms == 0 {
            state.stalled_ms = state.stalled_ms.saturating_add(dt_ms);
            if state.stalled_ms >= VEHICLE_STUCK_TRIGGER_MS {
                state.reverse_remaining_ms = VEHICLE_REVERSE_MANEUVER_MS;
                state.stalled_ms = 0;
                state.reverse_steer_sign = if state.reverse_steer_sign >= 0 { -1 } else { 1 };
            }
        }

        let to_wp = Vec2::new(next_waypoint.x - origin.x, next_waypoint.y - origin.y);
        let wp_dist = to_wp.length();
        let fwd_speed = vehicle.move_state.forward_speed();
        // Wheeled `bg_vmove` steering flips while rolling backwards: keep `right_move` turning
        // the nose the intended way whichever direction the hull is actually moving.
        let steer_dir: f32 = if spec.tracked || fwd_speed >= -1.0 {
            1.0
        } else {
            -1.0
        };
        let arc_radius = forward_arc_radius_to(origin, hull_yaw, next_waypoint);
        let min_radius = vehicle_turn_radius_at_speed(spec, 0.0);

        // A waypoint inside the minimum turning circle can't be reached driving forward: pure
        // pursuit would orbit it forever (#179). Back out until it's comfortably reachable.
        if state.turnaround_ms > 0
            && (wp_dist <= 16.0 || arc_radius >= min_radius * VEHICLE_TURNAROUND_EXIT_MARGIN)
        {
            state.turnaround_ms = 0;
        }
        if state.turnaround_ms == 0
            && !spec.tracked
            && wp_dist > 16.0
            && min_radius.is_finite()
            && arc_radius < min_radius
        {
            state.turnaround_ms = VEHICLE_TURNAROUND_MAX_MS;
        }

        if state.reverse_remaining_ms > 0 {
            state.reverse_remaining_ms = state.reverse_remaining_ms.saturating_sub(dt_ms);
            forward_move = -127;
            right_move = state.reverse_steer_sign.saturating_mul(127);
            reversing_unstuck = true;
        } else if wp_dist > 16.0 {
            let target_yaw = to_wp.y.atan2(to_wp.x).to_degrees();
            // Positive `yaw_err` means waypoint is to the LEFT; `bg_vmove` `right_move > 0`
            // turns RIGHT (decreasing Z-up yaw) while moving forward.
            let yaw_err = shortest_deg_delta(hull_yaw, target_yaw);
            let abs_err = yaw_err.abs();
            let toward: f32 = if yaw_err > 0.0 { -1.0 } else { 1.0 };

            // Steep slope awareness: keep full throttle and gentler steering near climb limit.
            let min_normal_z = (spec.max_climb_deg * 0.72).to_radians().cos();
            let on_steep_slope = vehicle.move_state.ground_normal.z < min_normal_z;

            if state.turnaround_ms > 0 {
                state.turnaround_ms = state.turnaround_ms.saturating_sub(dt_ms);
                forward_move = -96;
                right_move = (toward * steer_dir * 127.0) as i8;
                turning_around = true;
            } else if abs_err > 130.0 && wp_dist < 320.0 && !spec.tracked {
                // Wheeled truck tight turnaround: reverse with inverted Ackermann steer.
                forward_move = -96;
                right_move = (toward * steer_dir * 127.0) as i8;
            } else if spec.tracked && abs_err > 65.0 {
                // Tracked Tank neutral-steer in place toward sharp waypoint turns.
                forward_move = 0;
                right_move = (toward * 127.0) as i8;
            } else {
                let steer_scale = if on_steep_slope { 65.0 } else { 40.0 };
                let steer = (-yaw_err / steer_scale).clamp(-1.0, 1.0) * steer_dir;
                right_move = (steer * 127.0).round().clamp(-127.0, 127.0) as i8;
                let throttle: f32 = if on_steep_slope {
                    1.0
                } else if abs_err > 45.0 {
                    0.55
                } else if wp_dist < 140.0 && dist_to_goal < 260.0 {
                    0.45
                } else {
                    1.0
                };
                // `bg_vmove` throttle is acceleration, not a speed setpoint: govern speed so the
                // turning circle stays tighter than the arc to the waypoint, or the hull sails
                // past it and circles (#179).
                let omega = spec.turn_rate_deg_per_sec.to_radians();
                let speed_cap = if arc_radius.is_finite() && omega > 1e-3 {
                    let cap = arc_radius * omega * VEHICLE_TURN_SPEED_MARGIN;
                    cap.max(VEHICLE_TURN_SPEED_FLOOR)
                } else {
                    f32::INFINITY
                };
                forward_move = if fwd_speed > speed_cap + 40.0 {
                    -127
                } else if fwd_speed > speed_cap {
                    0
                } else {
                    (throttle * 127.0).round().clamp(-127.0, 127.0) as i8
                };
            }
        } else {
            let need_hull_pivot = spec.tracked
                && enemy_visible
                && vehicle.has_main_cannon()
                && spec
                    .seats
                    .first()
                    .and_then(|s| s.yaw_min_deg.zip(s.yaw_max_deg))
                    .is_some_and(|(lo, hi)| {
                        let rel = shortest_deg_delta(hull_yaw, desired_aim_angles.y);
                        rel < lo + 4.0 || rel > hi - 4.0
                    });
            if need_hull_pivot {
                let yaw_err = shortest_deg_delta(hull_yaw, desired_aim_angles.y);
                right_move = if yaw_err > 0.0 { -127 } else { 127 };
            } else {
                up_move = -127;
            }
            holding_position = true;
        }

        if !holding_position && state.track_progress(origin, dist_to_goal, dt_ms) {
            replan_requested = true;
        }
    }

    let mut cmd = UserCmd {
        server_time: server_time_ms,
        forward_move,
        right_move,
        up_move,
        ..UserCmd::default()
    };
    cmd.set_view_angles(desired_aim_angles.x, desired_aim_angles.y, 0.0);
    if fire_main_cannon || sound_horn {
        cmd.buttons |= buttons::BUTTON_ATTACK;
    }

    let vmove_input = VehicleMoveInput {
        server_time: server_time_ms,
        forward_move,
        right_move,
        up_move,
        driver_aim_angles: desired_aim_angles,
        has_driver: true,
        top_gunner_aim_angles: None,
    };

    VehicleDriveOutput {
        cmd,
        vmove_input,
        reversing_unstuck,
        holding_position,
        dismount_passengers,
        turning_around,
        replan_requested,
        sound_horn,
    }
}

/// Turret / top-MG aiming solution respecting projectile lead, elevation limits, and heat
/// discipline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleAimSolution {
    /// Clamped desired aim angles `[pitch, yaw, 0.0]` in id Tech 3 degrees.
    pub aim_angles_deg: Vec3,
    /// `true` when aligned within tolerance, inside pitch arc limits, and ready to fire.
    pub should_fire: bool,
    /// Computed 3D Z-up aim point (including target velocity lead).
    pub lead_point: Vec3,
}

/// Computes main-cannon turret aim angles with projectile lead (`main_cannon_speed`),
/// elevation arc clamping (`seats[0].pitch_min_deg..=pitch_max_deg`), and fire alignment (#160).
#[must_use]
pub fn compute_tank_cannon_aim(
    vehicle: &BotVehicleSnapshot,
    target_pos: Vec3,
    target_vel: Vec3,
    target_is_vehicle: bool,
    difficulty: BotDifficulty,
) -> VehicleAimSolution {
    let spec = &vehicle.spec;
    let muzzle = vehicle_cannon_muzzle_with_spec(&vehicle.move_state, spec).map_or(
        vehicle.move_state.origin + Vec3::new(0.0, 0.0, 74.0),
        |(m, _)| m,
    );
    let dist = muzzle.distance(target_pos).max(1.0);
    let speed = spec.main_cannon_speed.max(100.0);
    let lead_scale = match difficulty {
        BotDifficulty::Easy => 0.45,
        BotDifficulty::Normal => 0.70,
        BotDifficulty::Hard => 0.88,
        BotDifficulty::Expert | BotDifficulty::Insane => 1.0,
    };
    let flight_t = (dist / speed).min(2.5);
    // Aim slightly low against infantry to guarantee explosive splash (`256u`), center on hulls.
    let z_bias = if target_is_vehicle { 0.0 } else { -12.0 };
    let lead_point =
        target_pos + target_vel * (flight_t * lead_scale) + Vec3::new(0.0, 0.0, z_bias);
    let (raw_pitch, yaw) = look_angles_to(muzzle, lead_point);
    let (pitch_min, pitch_max, yaw_min, yaw_max) =
        spec.seats.first().map_or((-22.0, 12.0, None, None), |s| {
            (
                s.pitch_min_deg,
                s.pitch_max_deg,
                s.yaw_min_deg,
                s.yaw_max_deg,
            )
        });
    let clamped_pitch = raw_pitch.clamp(pitch_min, pitch_max);
    let rel_yaw = shortest_deg_delta(vehicle.move_state.hull_angles.y, yaw);
    let yaw_out_of_arc = yaw_min.is_some_and(|min| rel_yaw < min - 4.0)
        || yaw_max.is_some_and(|max| rel_yaw > max + 4.0);
    let out_of_arc = (raw_pitch - clamped_pitch).abs() > 4.0 || yaw_out_of_arc;

    let yaw_err = shortest_deg_delta(vehicle.move_state.turret_yaw, yaw).abs();
    let pitch_err = (vehicle.move_state.turret_pitch - clamped_pitch).abs();
    let fire_tol = if target_is_vehicle { 6.5 } else { 9.0 };
    let should_fire = vehicle.has_main_cannon()
        && vehicle.main_cannon_ready
        && !out_of_arc
        && yaw_err <= fire_tol
        && pitch_err <= fire_tol;

    VehicleAimSolution {
        aim_angles_deg: Vec3::new(clamped_pitch, yaw, 0.0),
        should_fire,
        lead_point,
    }
}

/// Computes mounted top-MG gunner aim angles with elevation clamping and heat discipline so bots
/// burst-fire instead of locking out the MG (#160).
#[must_use]
pub fn compute_tank_top_mg_aim(
    vehicle: &BotVehicleSnapshot,
    target_pos: Vec3,
    target_vel: Vec3,
    cooling_down: &mut bool,
) -> VehicleAimSolution {
    let spec = &vehicle.spec;
    let muzzle = vehicle_top_mg_muzzle_with_spec(&vehicle.move_state, spec).map_or(
        vehicle.move_state.origin + Vec3::new(0.0, 0.0, 96.0),
        |(m, _)| m,
    );
    let lead_point = target_pos + target_vel * 0.05;
    let (raw_pitch, yaw) = look_angles_to(muzzle, lead_point);
    let gunner_seat = spec
        .seats
        .iter()
        .find(|s| s.role == SeatRole::Gunner)
        .or_else(|| spec.seats.get(1))
        .or_else(|| spec.seats.first());
    let (pitch_min, pitch_max, yaw_min, yaw_max) =
        gunner_seat.map_or((-55.0, 18.0, None, None), |s| {
            (
                s.pitch_min_deg,
                s.pitch_max_deg,
                s.yaw_min_deg,
                s.yaw_max_deg,
            )
        });
    let clamped_pitch = raw_pitch.clamp(pitch_min, pitch_max);
    let mg_base_yaw = if spec.top_mg_attached_to_turret() {
        vehicle.move_state.turret_yaw
    } else {
        vehicle.move_state.hull_angles.y
    };
    let rel_yaw = shortest_deg_delta(mg_base_yaw, yaw);
    let yaw_out_of_arc = yaw_min.is_some_and(|min| rel_yaw < min - 5.0)
        || yaw_max.is_some_and(|max| rel_yaw > max + 5.0);
    let out_of_arc = (raw_pitch - clamped_pitch).abs() > 5.0 || yaw_out_of_arc;

    if vehicle.top_mg_overheated || vehicle.top_mg_heat >= TOP_MG_HEAT_STOP {
        *cooling_down = true;
    } else if vehicle.top_mg_heat <= TOP_MG_HEAT_RESUME {
        *cooling_down = false;
    }

    let yaw_err = shortest_deg_delta(vehicle.move_state.top_mg_yaw, yaw).abs();
    let pitch_err = (vehicle.move_state.top_mg_pitch - clamped_pitch).abs();
    let should_fire =
        vehicle.has_top_mg() && !*cooling_down && !out_of_arc && yaw_err <= 8.0 && pitch_err <= 8.0;

    VehicleAimSolution {
        aim_angles_deg: Vec3::new(clamped_pitch, yaw, 0.0),
        should_fire,
        lead_point,
    }
}

/// Infantry decision when encountering an enemy vehicle (Omni-bot `CLASS.VEHICLE_HVY` discipline).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AntiArmorDecision {
    /// Engage the vehicle hull directly using an appropriate anti-armor weapon/ordnance.
    EngageHull { weapon: i32, aim_point: Vec3 },
    /// Small-arms fallback: target an exposed vehicle occupant (Tank Top MG or Truck rear bed).
    TargetExposedOccupant { seat_index: u8, aim_point: Vec3 },
    /// Avoid wasting small-arms SMG fire on an armored tank hull with no exposed crew.
    AvoidArmoredHull,
}

/// Evaluates anti-armor weapon bias for an infantry bot facing `enemy_vehicle` (#160):
/// - Soldiers (`Panzerfaust`/`Bazooka`), Engineers (`M7`/`GPG40`/dynamite/landmines), Field Ops
///   (airstrike/artillery), and Covert Ops (satchel) engage armored hulls with anti-vehicle arms.
/// - Infantry holding only small arms never waste SMG ammo on armored Tank hulls; they target
///   exposed Top MG gunners / truck passengers instead, or seek cover when none are exposed.
#[must_use]
pub fn evaluate_infantry_vs_vehicle(
    bot_origin: Vec3,
    bot_class: BotClass,
    owned_weapons: &[i32],
    enemy_vehicle: &BotVehicleSnapshot,
) -> AntiArmorDecision {
    let spec = &enemy_vehicle.spec;
    let hull_mid_z = (spec.hull_maxs.z * 0.5).clamp(24.0, 48.0);
    let hull_center = enemy_vehicle.move_state.origin + Vec3::new(0.0, 0.0, hull_mid_z);
    let (surf_dist, _) = oriented_hull_surface_distance_for_bounds(
        bot_origin,
        enemy_vehicle.move_state.origin,
        enemy_vehicle.move_state.hull_angles,
        spec.hull_mins,
        spec.hull_maxs,
    );
    let has = |wp: i32| owned_weapons.contains(&wp);

    // 1. Class-appropriate anti-armor ordnance & explosives.
    let anti_armor_wp = match bot_class {
        BotClass::Soldier => {
            if has(WP_PANZERFAUST) {
                Some(WP_PANZERFAUST)
            } else if has(WP_BAZOOKA) {
                Some(WP_BAZOOKA)
            } else {
                None
            }
        }
        BotClass::Engineer => {
            if surf_dist <= 200.0 && has(WP_DYNAMITE) {
                Some(WP_DYNAMITE)
            } else if surf_dist <= 260.0 && has(WP_LANDMINE) {
                Some(WP_LANDMINE)
            } else if has(WP_M7) {
                Some(WP_M7)
            } else if has(WP_GPG40) {
                Some(WP_GPG40)
            } else {
                None
            }
        }
        BotClass::FieldOps => {
            if surf_dist <= 900.0 && has(WP_SMOKE_MARKER) {
                Some(WP_SMOKE_MARKER)
            } else if has(WP_BINOCULARS) {
                Some(WP_BINOCULARS)
            } else {
                None
            }
        }
        BotClass::CovertOps => (surf_dist <= 420.0 && has(WP_SATCHEL)).then_some(WP_SATCHEL),
        BotClass::Medic => None,
    };

    if let Some(weapon) = anti_armor_wp {
        return AntiArmorDecision::EngageHull {
            weapon,
            aim_point: hull_center,
        };
    }

    // 2. Small-arms priority: target any occupied exposed seat (mounted gunner or open passengers).
    for (idx, seat) in spec.seats.iter().enumerate() {
        if !seat.exposed {
            continue;
        }
        if enemy_vehicle.seats.get(idx).and_then(|s| *s).is_some()
            && let Some(pose) =
                vehicle_seat_world_transform_with_spec(&enemy_vehicle.move_state, spec, seat.index)
        {
            return AntiArmorDecision::TargetExposedOccupant {
                seat_index: seat.index,
                aim_point: pose.eye_origin,
            };
        }
    }

    // 3. Hand grenades against armored hulls when no exposed gunner is present and in throwing
    //    range (clear of self-splash).
    if enemy_vehicle.is_armored_against_small_arms() && (220.0..=920.0).contains(&surf_dist) {
        let grenade = if has(WP_GRENADE_LAUNCHER) {
            Some(WP_GRENADE_LAUNCHER)
        } else if has(WP_GRENADE_PINEAPPLE) {
            Some(WP_GRENADE_PINEAPPLE)
        } else {
            None
        };
        if let Some(weapon) = grenade {
            return AntiArmorDecision::EngageHull {
                weapon,
                aim_point: hull_center,
            };
        }
    }

    // 4. Soft-skinned vehicles can still be damaged by small arms; armored hulls cannot.
    if !enemy_vehicle.is_armored_against_small_arms() {
        let fallback_wp = owned_weapons.first().copied().unwrap_or(0);
        if fallback_wp > 0 {
            return AntiArmorDecision::EngageHull {
                weapon: fallback_wp,
                aim_point: hull_center,
            };
        }
    }

    AntiArmorDecision::AvoidArmoredHull
}

/// Engineer hull-perimeter crouched repair directive for a damaged friendly vehicle (#160).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleRepairDirective {
    /// Target damaged friendly vehicle entity number.
    pub vehicle_entity: i32,
    /// Recommended crouched cover stand position along the oriented hull perimeter.
    pub stand_pos: Vec3,
    /// Aim point on the hull surface for pliers repair.
    pub aim_point: Vec3,
    /// Always `true`: Engineers crouch behind the hull for cover while repairing.
    pub crouch: bool,
    /// `true` when `bot_origin` is already inside [`VEHICLE_REPAIR_REACH`].
    pub in_repair_reach: bool,
    /// Repair urgency score (higher for human-crewed and critically damaged vehicles).
    pub priority: f32,
}

/// Finds the highest-priority damaged friendly vehicle for a nearby bot Engineer to repair from
/// a crouched cover position on the oriented hull perimeter (#160).
#[must_use]
pub fn find_vehicle_repair_directive(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    threat_origin: Option<Vec3>,
    vehicles: &[BotVehicleSnapshot],
    max_search_dist: f32,
) -> Option<VehicleRepairDirective> {
    if bot_class != BotClass::Engineer {
        return None;
    }
    let my_team = bot_team.to_entity_team();
    if !matches!(my_team, EntityTeam::Axis | EntityTeam::Allies) {
        return None;
    }

    let mut best: Option<VehicleRepairDirective> = None;
    for v in vehicles {
        if v.move_state.destroyed
            || v.health <= 0
            || v.health >= v.max_health
            || v.team != my_team
            || v.incoming_hazard
        {
            continue;
        }
        let spec = &v.spec;
        let (surf_dist, closest_hull) = oriented_hull_surface_distance_for_bounds(
            bot_origin,
            v.move_state.origin,
            v.move_state.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
        );
        if surf_dist > max_search_dist {
            continue;
        }
        let missing_frac = 1.0 - v.health_fraction();
        let mut priority = 60.0 + missing_frac * 90.0 - surf_dist * 0.05;
        if v.has_human_crew() {
            priority += 45.0;
        }
        if v.is_tracked() || v.has_main_cannon() {
            priority += 15.0;
        }

        // Compute a crouched repair stand spot along the oriented hull perimeter opposite
        // `threat_origin` (or behind the hull tail when no threat direction is known).
        let stand_pos = if let Some(obb) = OrientedBox::new(
            v.move_state.origin,
            v.move_state.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
        ) {
            let away_dir = threat_origin
                .map(|t| {
                    let d = Vec2::new(obb.center.x - t.x, obb.center.y - t.y);
                    if d.length_squared() > 1e-2 {
                        let n = d.normalize();
                        Vec3::new(n.x, n.y, 0.0)
                    } else {
                        -obb.axes[0]
                    }
                })
                .unwrap_or(-obb.axes[0]);
            // Choose whichever principal horizontal hull axis best shields from the threat.
            let proj_fwd = away_dir.dot(obb.axes[0]);
            let proj_left = away_dir.dot(obb.axes[1]);
            let (axis, ext) = if proj_fwd.abs() >= proj_left.abs() {
                (obb.axes[0] * proj_fwd.signum(), obb.half_extents.x)
            } else {
                (obb.axes[1] * proj_left.signum(), obb.half_extents.y)
            };
            let raw = obb.center + axis * (ext + 36.0);
            Vec3::new(raw.x, raw.y, v.move_state.origin.z + 18.0)
        } else {
            closest_hull
        };

        let directive = VehicleRepairDirective {
            vehicle_entity: v.entity_num,
            stand_pos,
            aim_point: closest_hull,
            crouch: true,
            in_repair_reach: surf_dist <= VEHICLE_REPAIR_REACH,
            priority,
        };
        if best.is_none_or(|prev| directive.priority > prev.priority) {
            best = Some(directive);
        }
    }
    best
}

/// Reason a bot crew member should immediately bail out of a vehicle (`+activate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BailoutReason {
    /// Hull HP dropped to critical threshold or vehicle is destroyed.
    CriticalDamage,
    /// Vehicle is flipped on its side/roof or immobilized for too long.
    ImmobilizedOrFlipped,
    /// Incoming airstrike, artillery barrage, or planted satchel charge near the hull.
    IncomingOrdnance,
}

/// Determines whether a seated bot should bail out of `vehicle` to fight on foot or escape (#160).
#[must_use]
pub fn should_bail_out(vehicle: &BotVehicleSnapshot, immobilized_ms: u32) -> Option<BailoutReason> {
    if vehicle.incoming_hazard {
        return Some(BailoutReason::IncomingOrdnance);
    }
    if vehicle.move_state.destroyed
        || (vehicle.max_health > 0
            && vehicle.health * 100 <= vehicle.max_health * VEHICLE_CRITICAL_HEALTH_PCT)
    {
        return Some(BailoutReason::CriticalDamage);
    }
    let flipped = vehicle.move_state.hull_angles.x.abs() > 62.0
        || vehicle.move_state.hull_angles.z.abs() > 62.0
        || vehicle.move_state.ground_normal.z < 0.35;
    if flipped || immobilized_ms >= VEHICLE_IMMOBILIZED_BAILOUT_MS {
        return Some(BailoutReason::ImmobilizedOrFlipped);
    }
    None
}

#[cfg(test)]
mod tests;
