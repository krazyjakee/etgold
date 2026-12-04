//! Multi-crew vehicle AI for native `etgold-server` bots (#160): Tank & Transport Truck
//! discovery, boarding, human co-crewing, `bg_vmove` driving with road-preferred pathing and
//! reverse-turn unstuck, main cannon / top MG gunning, infantry anti-armor weapon bias, oriented
//! hull-perimeter Engineer repair, and survival bailout.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

use std::sync::Arc;

use etgold_net::{UserCmd, buttons};
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_BINOCULARS, WP_DYNAMITE, WP_GPG40, WP_LANDMINE, WP_M7, WP_PANZERFAUST,
    WP_SATCHEL, WP_SMOKE_MARKER,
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

/// Health percentage (`0..=100`) at or below which bot crew bails out before hull explosion.
pub const VEHICLE_CRITICAL_HEALTH_PCT: i32 = 15;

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
            if human_driver { 130.0 } else { 75.0 }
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
        }
    }

    /// Resets transient stall and pause timers (e.g. when entering a new vehicle).
    pub fn reset(&mut self) {
        self.last_progress_pos = None;
        self.stalled_ms = 0;
        self.reverse_remaining_ms = 0;
        self.pickup_pause_ms = 0;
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
}

/// Synthesizes physics-true `bg_vmove` throttle, steering, braking, slope-aware climb control,
/// Tank standoff holding, Transport Truck ferry/dismount, and reverse-turn unstuck inputs (#160).
#[allow(clippy::too_many_arguments)]
pub fn step_vehicle_driver(
    state: &mut VehicleDriverState,
    vehicle: &BotVehicleSnapshot,
    server_time_ms: i32,
    dt_ms: u32,
    next_waypoint: Vec3,
    final_goal: Vec3,
    enemy_visible: bool,
    nearby_ally_origins: &[Vec3],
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

    // 1. Troop transport brief pickup pause for nearby unseated allies.
    if should_truck_pause_for_allies(vehicle, nearby_ally_origins, state.pickup_pause_ms) {
        state.pickup_pause_ms = state.pickup_pause_ms.saturating_add(dt_ms);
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
        let to_goal = Vec2::new(final_goal.x - origin.x, final_goal.y - origin.y);
        let goal_yaw = to_goal.y.atan2(to_goal.x).to_degrees();
        let yaw_err = shortest_deg_delta(hull_yaw, goal_yaw);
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

        if state.reverse_remaining_ms > 0 {
            state.reverse_remaining_ms = state.reverse_remaining_ms.saturating_sub(dt_ms);
            forward_move = -127;
            right_move = state.reverse_steer_sign.saturating_mul(127);
            reversing_unstuck = true;
        } else {
            let to_wp = Vec2::new(next_waypoint.x - origin.x, next_waypoint.y - origin.y);
            let wp_dist = to_wp.length();
            if wp_dist > 16.0 {
                let target_yaw = to_wp.y.atan2(to_wp.x).to_degrees();
                // Positive `yaw_err` means waypoint is to the LEFT; `bg_vmove` `right_move > 0`
                // turns RIGHT (decreasing Z-up yaw).
                let yaw_err = shortest_deg_delta(hull_yaw, target_yaw);
                let abs_err = yaw_err.abs();

                // Steep slope awareness: keep full throttle and gentler steering near climb limit.
                let min_normal_z = (spec.max_climb_deg * 0.72).to_radians().cos();
                let on_steep_slope = vehicle.move_state.ground_normal.z < min_normal_z;

                if abs_err > 130.0 && wp_dist < 320.0 && !spec.tracked {
                    // Wheeled truck tight turnaround: reverse with inverted Ackermann steer.
                    forward_move = -96;
                    right_move = if yaw_err > 0.0 { 127 } else { -127 };
                } else if spec.tracked && abs_err > 65.0 {
                    // Tracked Tank neutral-steer in place toward sharp waypoint turns.
                    forward_move = 0;
                    right_move = if yaw_err > 0.0 { -127 } else { 127 };
                } else {
                    let steer_scale = if on_steep_slope { 65.0 } else { 40.0 };
                    let steer = (-yaw_err / steer_scale).clamp(-1.0, 1.0);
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
                    forward_move = (throttle * 127.0).round().clamp(-127.0, 127.0) as i8;
                }
            } else {
                up_move = -127;
                holding_position = true;
            }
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
    if fire_main_cannon {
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
    let mg_base_yaw = if spec.turret_slew_deg_per_sec > 0.0 {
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

    // 3. Soft-skinned vehicles can still be damaged by small arms; armored hulls cannot.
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
mod tests {
    use etgold_physics::bg_classes::WP_MP40;
    use etgold_physics::{VehicleDefRegistry, VehicleDefinition};

    use super::*;

    const TEST_JEEP_VEHICLE_TOML: &str = r#"
schema_version = 1
name = "jeep"
display_name = "Recon Jeep"
class = "wheeled"

[hull]
mins = [-76.0, -38.0, 0.0]
maxs = [76.0, 38.0, 68.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
superstructure_half_length = 0.0

[handling]
max_forward_speed = 520.0
max_reverse_speed = 160.0
acceleration = 360.0
brake_decel = 480.0
rolling_drag = 1.2
lateral_grip = 8.5
turn_rate_deg_per_sec = 82.0
max_steer_angle_deg = 36.0
wheel_radius = 16.0
step_height = 20.0
max_climb_deg = 32.0

[suspension]
probes = [
    [52.0, 30.0],
    [52.0, -30.0],
    [-52.0, 30.0],
    [-52.0, -30.0],
]
sag = 6.0
travel = 12.0
droop = 10.0
damping = 0.4
tilt_rate = 11.0
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.4
explosive = 1.0
anti_tank = 1.5
satchel = 1.5
landmine = 1.5
airstrike = 1.0
artillery = 1.0
flamethrower = 0.8

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [10.0, 14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 68.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
weapon_slot = "top_mg"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
exit_local_offset = [-104.0, 0.0, 0.0]

[[seats]]
label = "Shotgun"
role = "passenger"
attach_tag = "tag_seat_pass_1"
local_offset = [10.0, -14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = true
pitch_min_deg = -70.0
pitch_max_deg = 55.0
exit_local_offset = [10.0, -68.0, 0.0]

[weapons.top_mg]
weapon_ref = "mg42"
pivot_offset = [-36.0, 0.0, 56.0]
muzzle_tag = "tag_muzzle_top_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
model_lod1 = "models/vehicles/jeep_lod1.glb"
hull_node = "hull"
top_mg_node = "top_mg_mount"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]
"#;

    fn mk_vehicle(
        entity_num: i32,
        vehicle_type: VehicleType,
        team: EntityTeam,
        origin: Vec3,
        yaw_deg: f32,
        health: i32,
    ) -> BotVehicleSnapshot {
        let reg = VehicleDefRegistry::with_builtins();
        let def_id = VehicleDefId::from_vehicle_type(vehicle_type);
        let spec = Arc::new(reg.get_spec(def_id).expect("built-in vehicle spec").clone());
        let max_health = spec.max_health;
        let seat_count = spec.seats.len();
        BotVehicleSnapshot {
            entity_num,
            vehicle_type,
            def_id,
            spec,
            team,
            move_state: VehicleMoveState::spawn(vehicle_type, origin, yaw_deg, 1000),
            health,
            max_health,
            seats: vec![None; seat_count],
            main_cannon_ready: true,
            top_mg_heat: 0,
            top_mg_overheated: false,
            incoming_hazard: false,
        }
    }

    fn mk_custom_jeep(
        entity_num: i32,
        team: EntityTeam,
        origin: Vec3,
        yaw_deg: f32,
        health: i32,
    ) -> BotVehicleSnapshot {
        let def = VehicleDefinition::parse_toml(TEST_JEEP_VEHICLE_TOML).expect("valid jeep toml");
        let spec = Arc::new(def.to_vehicle_spec());
        let max_health = spec.max_health;
        let seat_count = spec.seats.len();
        BotVehicleSnapshot {
            entity_num,
            vehicle_type: VehicleType::TransportTruck,
            def_id: VehicleDefId(VehicleDefId::FIRST_CUSTOM_ID),
            spec,
            team,
            move_state: VehicleMoveState::spawn(VehicleType::TransportTruck, origin, yaw_deg, 1000),
            health,
            max_health,
            seats: vec![None; seat_count],
            main_cannon_ready: false,
            top_mg_heat: 0,
            top_mg_overheated: false,
            incoming_hazard: false,
        }
    }

    #[test]
    fn boarding_prioritizes_human_co_crewing_and_never_hijacks_human_seats() {
        let mut tank = mk_vehicle(
            512,
            VehicleType::Tank,
            EntityTeam::Axis,
            Vec3::ZERO,
            0.0,
            600,
        );
        // Human drives seat 0; Top MG seat 1 is open.
        tank.seats[0] = Some(VehicleSeatOccupant {
            client_num: 1,
            is_human: true,
        });
        let truck = mk_vehicle(
            513,
            VehicleType::TransportTruck,
            EntityTeam::Axis,
            Vec3::new(150.0, 0.0, 0.0),
            0.0,
            300,
        );

        let decision = select_vehicle_to_board(
            Vec3::new(170.0, 0.0, 24.0),
            BotTeam::Axis,
            BotClass::Soldier,
            &[tank.clone(), truck],
            800.0,
        )
        .expect("should board human tank top MG");
        assert_eq!(decision.vehicle_entity, 512);
        assert_eq!(decision.seat_index, 1);
        assert_eq!(decision.role, SeatRole::Gunner);
        assert!(decision.in_enter_reach);

        // Once both seats are occupied, tank is skipped (never hijacked).
        tank.seats[1] = Some(VehicleSeatOccupant {
            client_num: 2,
            is_human: false,
        });
        let none = select_vehicle_to_board(
            Vec3::new(50.0, 0.0, 24.0),
            BotTeam::Axis,
            BotClass::Soldier,
            &[tank],
            800.0,
        );
        assert!(none.is_none());
    }

    #[test]
    fn vehicle_driver_steers_pauses_for_allies_and_executes_reverse_turn_unstuck() {
        // 1. Transport truck pauses for nearby ally, then dismounts at frontline standoff.
        let truck = mk_vehicle(
            513,
            VehicleType::TransportTruck,
            EntityTeam::Allies,
            Vec3::ZERO,
            0.0,
            300,
        );
        let mut drv = VehicleDriverState::new();
        let pause = step_vehicle_driver(
            &mut drv,
            &truck,
            1000,
            50,
            Vec3::new(1000.0, 0.0, 0.0),
            Vec3::new(2000.0, 0.0, 0.0),
            false,
            &[Vec3::new(-180.0, 40.0, 18.0)],
            Vec3::ZERO,
            false,
        );
        assert!(pause.holding_position);
        assert_eq!(pause.cmd.up_move, -127);

        // 2. Waypoint to the left (+Y while facing +X yaw=0) steers left (`right_move < 0`).
        let mut drv2 = VehicleDriverState::new();
        let left_turn = step_vehicle_driver(
            &mut drv2,
            &truck,
            1050,
            50,
            Vec3::new(400.0, 300.0, 0.0),
            Vec3::new(2000.0, 300.0, 0.0),
            false,
            &[],
            Vec3::ZERO,
            false,
        );
        assert!(left_turn.cmd.forward_move > 0);
        assert!(left_turn.cmd.right_move < 0);

        // 3. Stalling for >= VEHICLE_STUCK_TRIGGER_MS triggers reverse-turn unstuck maneuver.
        let mut unstuck_seen = false;
        for step in 0..24 {
            let out = step_vehicle_driver(
                &mut drv2,
                &truck,
                1100 + step * 50,
                50,
                Vec3::new(500.0, 0.0, 0.0),
                Vec3::new(2000.0, 0.0, 0.0),
                false,
                &[],
                Vec3::ZERO,
                false,
            );
            if out.reversing_unstuck {
                assert!(out.cmd.forward_move < 0);
                assert_ne!(out.cmd.right_move, 0);
                unstuck_seen = true;
                break;
            }
        }
        assert!(
            unstuck_seen,
            "stalled vehicle must trigger reverse-turn unstuck"
        );

        // 4. Truck reaching frontline standoff brakes and signals passenger dismount.
        let drop = step_vehicle_driver(
            &mut drv2,
            &truck,
            3000,
            50,
            Vec3::new(200.0, 0.0, 0.0),
            Vec3::new(300.0, 0.0, 0.0),
            false,
            &[],
            Vec3::ZERO,
            false,
        );
        assert!(drop.dismount_passengers);
        assert_eq!(drop.cmd.up_move, -127);
    }

    #[test]
    fn tank_cannon_lead_arc_clamping_and_top_mg_heat_discipline() {
        let mut tank = mk_vehicle(
            512,
            VehicleType::Tank,
            EntityTeam::Axis,
            Vec3::ZERO,
            0.0,
            600,
        );
        // Moving enemy vehicle at +1200 X traveling +200 Y -> lead point shifts +Y.
        let aim = compute_tank_cannon_aim(
            &tank,
            Vec3::new(1200.0, 0.0, 74.0),
            Vec3::new(0.0, 200.0, 0.0),
            true,
            BotDifficulty::Expert,
        );
        assert!(aim.lead_point.y > 70.0);
        assert!(aim.aim_angles_deg.y > 0.0);
        assert!(aim.should_fire);

        // Target high overhead exceeds main cannon elevation limit (-22 deg) -> clamped, no fire.
        let high = compute_tank_cannon_aim(
            &tank,
            Vec3::new(200.0, 0.0, 600.0),
            Vec3::ZERO,
            false,
            BotDifficulty::Hard,
        );
        let min_pitch = vehicle_spec(VehicleType::Tank).seats[0].pitch_min_deg;
        assert!((high.aim_angles_deg.x - min_pitch).abs() <= 1e-3);
        assert!(!high.should_fire);

        // Top MG stops firing at heat >= TOP_MG_HEAT_STOP and resumes below TOP_MG_HEAT_RESUME.
        let mut cooling = false;
        tank.top_mg_heat = TOP_MG_HEAT_STOP;
        let hot =
            compute_tank_top_mg_aim(&tank, Vec3::new(500.0, 0.0, 96.0), Vec3::ZERO, &mut cooling);
        assert!(cooling);
        assert!(!hot.should_fire);

        tank.top_mg_heat = TOP_MG_HEAT_RESUME;
        let cool =
            compute_tank_top_mg_aim(&tank, Vec3::new(500.0, 0.0, 96.0), Vec3::ZERO, &mut cooling);
        assert!(!cooling);
        assert!(cool.should_fire);
    }

    #[test]
    fn infantry_anti_armor_bias_targets_exposed_gunners_or_uses_ordnance() {
        let mut enemy_tank = mk_vehicle(
            512,
            VehicleType::Tank,
            EntityTeam::Allies,
            Vec3::ZERO,
            0.0,
            600,
        );

        // SMG-only Medic against buttoned-up Tank avoids wasting small arms on armored hull.
        let avoid = evaluate_infantry_vs_vehicle(
            Vec3::new(400.0, 0.0, 24.0),
            BotClass::Medic,
            &[WP_MP40],
            &enemy_tank,
        );
        assert_eq!(avoid, AntiArmorDecision::AvoidArmoredHull);

        // Once enemy occupies exposed Top MG seat 1, SMG infantry targets the exposed gunner.
        enemy_tank.seats[1] = Some(VehicleSeatOccupant {
            client_num: 9,
            is_human: true,
        });
        let gunner = evaluate_infantry_vs_vehicle(
            Vec3::new(400.0, 0.0, 24.0),
            BotClass::Medic,
            &[WP_MP40],
            &enemy_tank,
        );
        assert!(matches!(
            gunner,
            AntiArmorDecision::TargetExposedOccupant { seat_index: 1, .. }
        ));

        // Panzerfaust Soldier engages the tank hull directly.
        let panzer = evaluate_infantry_vs_vehicle(
            Vec3::new(600.0, 0.0, 24.0),
            BotClass::Soldier,
            &[WP_MP40, WP_PANZERFAUST],
            &enemy_tank,
        );
        assert!(matches!(
            panzer,
            AntiArmorDecision::EngageHull {
                weapon: WP_PANZERFAUST,
                ..
            }
        ));

        // Covert Ops with Satchel close to hull engages with Satchel.
        let satchel = evaluate_infantry_vs_vehicle(
            Vec3::new(220.0, 0.0, 24.0),
            BotClass::CovertOps,
            &[WP_SATCHEL],
            &enemy_tank,
        );
        assert!(matches!(
            satchel,
            AntiArmorDecision::EngageHull {
                weapon: WP_SATCHEL,
                ..
            }
        ));
    }

    #[test]
    fn engineer_hull_perimeter_repair_and_vehicle_bailout_conditions() {
        let mut friendly_tank = mk_vehicle(
            512,
            VehicleType::Tank,
            EntityTeam::Axis,
            Vec3::ZERO,
            0.0,
            320,
        );
        friendly_tank.seats[0] = Some(VehicleSeatOccupant {
            client_num: 3,
            is_human: true,
        });

        // Threat from +X (1000, 0, 0) -> Engineer crouches on the sheltered -X rear hull side.
        let rep = find_vehicle_repair_directive(
            Vec3::new(-180.0, 0.0, 24.0),
            BotTeam::Axis,
            BotClass::Engineer,
            Some(Vec3::new(1000.0, 0.0, 24.0)),
            &[friendly_tank.clone()],
            600.0,
        )
        .expect("engineer repair directive");
        assert!(rep.crouch);
        assert!(rep.in_repair_reach);
        assert!(
            rep.stand_pos.x < -100.0,
            "must shelter behind rear hull away from +X threat"
        );

        // Bailout checks: healthy -> None, critical HP -> CriticalDamage, incoming airstrike ->
        // IncomingOrdnance, flipped -> ImmobilizedOrFlipped.
        assert_eq!(should_bail_out(&friendly_tank, 0), None);

        let mut crit = friendly_tank.clone();
        crit.health = 60;
        assert_eq!(
            should_bail_out(&crit, 0),
            Some(BailoutReason::CriticalDamage)
        );

        let mut strike = friendly_tank.clone();
        strike.incoming_hazard = true;
        assert_eq!(
            should_bail_out(&strike, 0),
            Some(BailoutReason::IncomingOrdnance)
        );

        let mut flipped = friendly_tank;
        flipped.move_state.hull_angles.z = 75.0;
        assert_eq!(
            should_bail_out(&flipped, 0),
            Some(BailoutReason::ImmobilizedOrFlipped)
        );
    }

    #[test]
    fn custom_wheeled_jeep_boarding_driving_gunning_anti_armor_and_repair() {
        let mut jeep = mk_custom_jeep(520, EntityTeam::Allies, Vec3::ZERO, 0.0, 180);
        assert_eq!(jeep.vehicle_class(), VehicleClass::Wheeled);
        assert!(!jeep.is_tracked());
        assert!(jeep.has_top_mg());
        assert!(!jeep.has_main_cannon());
        assert!(!jeep.is_armored_against_small_arms());

        // 1. Empty jeep: bot boards Driver seat 0.
        let drv_board = select_vehicle_to_board(
            Vec3::new(90.0, 0.0, 18.0),
            BotTeam::Allies,
            BotClass::Soldier,
            &[jeep.clone()],
            600.0,
        )
        .expect("bot boards empty custom jeep as driver");
        assert_eq!(drv_board.vehicle_entity, 520);
        assert_eq!(drv_board.seat_index, 0);
        assert_eq!(drv_board.role, SeatRole::Driver);
        assert!(drv_board.in_enter_reach);

        // 2. Human driving seat 0: second bot prefers Top MG Gunner seat 1 over Passenger seat 2.
        jeep.seats[0] = Some(VehicleSeatOccupant {
            client_num: 1,
            is_human: true,
        });
        let gun_board = select_vehicle_to_board(
            Vec3::new(90.0, 0.0, 18.0),
            BotTeam::Allies,
            BotClass::Soldier,
            &[jeep.clone()],
            600.0,
        )
        .expect("bot co-crews custom jeep MG gunner seat");
        assert_eq!(gun_board.seat_index, 1);
        assert_eq!(gun_board.role, SeatRole::Gunner);

        // 3. Driving & gunning: wheeled steering turns toward waypoint; top MG aims and fires.
        let mut drv_state = VehicleDriverState::new();
        let drive = step_vehicle_driver(
            &mut drv_state,
            &jeep,
            1000,
            50,
            Vec3::new(400.0, 220.0, 0.0),
            Vec3::new(1500.0, 220.0, 0.0),
            false,
            &[],
            Vec3::ZERO,
            false,
        );
        assert!(drive.cmd.forward_move > 0);
        assert!(drive.cmd.right_move < 0);

        let mut cooling = false;
        let mg_aim =
            compute_tank_top_mg_aim(&jeep, Vec3::new(500.0, 0.0, 56.0), Vec3::ZERO, &mut cooling);
        assert!(mg_aim.should_fire);

        // 4. Enemy SMG infantry engages soft-skinned custom jeep hull or exposed occupants.
        let vs_jeep = evaluate_infantry_vs_vehicle(
            Vec3::new(350.0, 0.0, 24.0),
            BotClass::Medic,
            &[WP_MP40],
            &jeep,
        );
        assert!(matches!(
            vs_jeep,
            AntiArmorDecision::TargetExposedOccupant { seat_index: 0, .. }
        ));
        let empty_jeep = mk_custom_jeep(521, EntityTeam::Allies, Vec3::ZERO, 0.0, 180);
        let vs_empty = evaluate_infantry_vs_vehicle(
            Vec3::new(350.0, 0.0, 24.0),
            BotClass::Medic,
            &[WP_MP40],
            &empty_jeep,
        );
        assert!(matches!(
            vs_empty,
            AntiArmorDecision::EngageHull {
                weapon: WP_MP40,
                ..
            }
        ));

        // 5. Engineer repairs damaged friendly custom jeep and path filter adapts to hull width.
        let mut damaged_jeep = jeep;
        damaged_jeep.health = 90;
        let rep = find_vehicle_repair_directive(
            Vec3::new(-110.0, 0.0, 18.0),
            BotTeam::Allies,
            BotClass::Engineer,
            Some(Vec3::new(800.0, 0.0, 18.0)),
            &[damaged_jeep.clone()],
            500.0,
        )
        .expect("engineer repairs damaged custom jeep");
        assert!(rep.crouch);
        assert!(rep.in_repair_reach);
        let filter = vehicle_path_filter_for_spec(BotTeam::Allies, &damaged_jeep.spec);
        assert!(filter.min_clearance >= 48.0 && filter.min_clearance < TANK_NAV_CLEARANCE);
    }
}
