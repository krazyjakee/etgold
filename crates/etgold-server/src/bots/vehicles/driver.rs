//! Turn-radius geometry, vehicle navmesh filtering, and `bg_vmove` bot driver controller.

use etgold_net::{UserCmd, buttons};
use etgold_physics::{
    DynamicVehicleSpec, SeatRole, VehicleMoveInput, VehicleType, shortest_deg_delta,
};
use glam::{Vec2, Vec3};

use super::super::path::{AreaCostWeights, BotTeam, PathFilter};
use super::boarding::{ally_heading_for_vehicle, should_truck_pause_for_allies};
use super::{
    BotVehicleSnapshot, TANK_NAV_CLEARANCE, TANK_STANDOFF_MAX, TANK_STANDOFF_MIN,
    TRUCK_DISMOUNT_DIST, TRUCK_NAV_CLEARANCE, TRUCK_PICKUP_GRACE_MS, TRUCK_PICKUP_RADIUS,
    TRUCK_PICKUP_REARM_DIST, TRUCK_PICKUP_REHONK_MS, VEHICLE_NO_PROGRESS_ABANDON_STRIKES,
    VEHICLE_PICKUP_MAX_START_SPEED, VEHICLE_PROGRESS_GOAL_EPS, VEHICLE_PROGRESS_MIN_DISPLACEMENT,
    VEHICLE_PROGRESS_WINDOW_MS, VEHICLE_REVERSE_MANEUVER_MS, VEHICLE_STUCK_TRIGGER_MS,
    WHEELED_FULL_STEER_SPEED,
};

/// Net displacement must also be at least this fraction of the distance actually driven in the
/// window: a fast orbit covers a lot of ground without going anywhere.
const VEHICLE_PROGRESS_DISPLACEMENT_RATIO: f32 = 0.35;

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
/// it can steer reaches it, so pure pursuit would orbit it forever. Always `false` for tracked
/// hulls, which pivot in place.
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

/// Duration (ms) to hold Tank hull-down standoff after an enemy briefly leaves LOS (prevents
/// brake/accelerate lurching on 10 Hz perception flicker).
const TANK_STANDOFF_HYSTERESIS_MS: u32 = 1_500;

/// Duration (ms) of one water-hazard reverse escape maneuver.
const VEHICLE_WATER_ESCAPE_MS: u32 = 1_100;

/// Consecutive stalls within [`VEHICLE_STALL_CLEAR_DIST`] before the driver abandons the vehicle
/// instead of repeatedly ramming the same wall.
const VEHICLE_CONSECUTIVE_STALL_ABANDON: u8 = 4;

/// Distance (Quake units) a hull must clear from its initial stall position to reset the
/// consecutive-stall counter.
const VEHICLE_STALL_CLEAR_DIST: f32 = 192.0;

/// Road-preferred [`PathFilter`] derived from any data-driven [`DynamicVehicleSpec`]'s hull width,
/// maximum climb angle, and tracked/wheeled/amphibious/watercraft class.
#[must_use]
pub fn vehicle_path_filter_for_spec(team: BotTeam, spec: &DynamicVehicleSpec) -> PathFilter {
    if spec.class.is_watercraft_only() {
        let half_width = spec.hull_mins.y.abs().max(spec.hull_maxs.y.abs());
        return PathFilter::watercraft(team, (half_width + 12.0).clamp(18.0, 64.0));
    }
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
    let mut filter = if spec.class.is_amphibious() {
        PathFilter::amphibious(team, clearance)
    } else {
        vehicle_path_filter_with_clearance(team, clearance)
    };
    let safe_climb_deg = (spec.max_climb_deg.clamp(10.0, 60.0) - 2.0).max(8.0);
    filter.min_normal_z = safe_climb_deg.to_radians().cos();
    filter
}

fn vehicle_path_filter_with_clearance(team: BotTeam, clearance: f32) -> PathFilter {
    let mut filter = PathFilter::vehicle(team, clearance);
    filter.costs = AreaCostWeights {
        road_vehicle: 1.0,
        // Strongly prefer tagged roads & bridges while still allowing genuine major (>2.6x)
        // drivable off-road shortcuts when terrain clearance and slope allow.
        walkable: 2.6,
        ..AreaCostWeights::default()
    };
    filter
}

/// Persistent per-vehicle driver state tracking unstuck reverse-turn maneuvers, water escapes,
/// standoff hysteresis, and truck pickup pauses.
#[derive(Debug, Clone, Default)]
pub struct VehicleDriverState {
    last_progress_pos: Option<Vec3>,
    stalled_ms: u32,
    reverse_remaining_ms: u32,
    reverse_steer_sign: i8,
    obstacle_turn: i8,
    obstacle_hold_ms: u32,
    stall_anchor: Option<Vec3>,
    consecutive_stalls: u8,
    water_escape_ms: u32,
    water_escape_steer: i8,
    standoff_hold_ms: u32,
    standoff_pivoting: bool,
    tank_pivoting: bool,
    pickup_pause_ms: u32,
    /// `true` while the previous tick was a passenger pickup pause.
    pickup_pausing: bool,
    /// Where the last pickup pause ended; no new pause until the hull is
    /// [`TRUCK_PICKUP_REARM_DIST`] away from it.
    pickup_done_pos: Option<Vec3>,
    /// Remaining reverse turnaround (ms) for a waypoint inside the minimum turning circle or
    /// behind the hull.
    turnaround_ms: u32,
    /// Latched turnaround steering sign (`-1` or `+1`) preventing `±180°` wrap chatter.
    turnaround_steer_sign: i8,
    /// Hull position at the start of the current progress window.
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
    /// Set once [`VEHICLE_NO_PROGRESS_ABANDON_STRIKES`] windows in a row made no progress or the
    /// hull stalled repeatedly in place.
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
            obstacle_turn: 0,
            obstacle_hold_ms: 0,
            stall_anchor: None,
            consecutive_stalls: 0,
            water_escape_ms: 0,
            water_escape_steer: 127,
            standoff_hold_ms: 0,
            standoff_pivoting: false,
            tank_pivoting: false,
            pickup_pause_ms: 0,
            pickup_pausing: false,
            pickup_done_pos: None,
            turnaround_ms: 0,
            turnaround_steer_sign: 1,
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
        self.obstacle_turn = 0;
        self.obstacle_hold_ms = 0;
        self.last_progress_pos = None;
        self.stalled_ms = 0;
        self.reverse_remaining_ms = 0;
        self.stall_anchor = None;
        self.consecutive_stalls = 0;
        self.water_escape_ms = 0;
        self.water_escape_steer = 127;
        self.standoff_hold_ms = 0;
        self.standoff_pivoting = false;
        self.tank_pivoting = false;
        self.pickup_pause_ms = 0;
        self.pickup_pausing = false;
        self.pickup_done_pos = None;
        self.turnaround_ms = 0;
        self.turnaround_steer_sign = 1;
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

/// Additional local sensor & path-lookahead context supplied by the bot runtime to
/// [`step_vehicle_driver_with_context`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VehicleDriveContext {
    /// Distance (Quake units) to the most constraining upcoming corner along the active path and
    /// its turn angle in degrees (`0..=180`), used for anticipatory corner braking.
    pub upcoming_corner: Option<(f32, f32)>,
    /// Normalized lateral steering bias (`-1.0` = hard left, `+1.0` = hard right) from local
    /// wall, vehicle, and friendly-infantry whiskers.
    pub obstacle_steer_bias: f32,
    /// Optional forward speed cap (Quake units/sec) imposed by an obstacle directly ahead
    /// (`Some(0.0)` = immediate frontal blockage).
    pub obstacle_speed_cap: Option<f32>,
    /// Forward-frame escape direction for a static obstacle across the hull's path.
    /// Zero for a clear lane or when yielding to infantry.
    pub obstacle_turn: i8,
    /// Preferred reverse steering sign (`-1` or `+1`, `0` = alternate automatically) turning the
    /// nose toward the clearer side during unstuck backing.
    pub clear_reverse_steer: i8,
    /// `true` when space directly behind the hull is blocked by geometry, another vehicle, or
    /// fatal water.
    pub rear_blocked: bool,
    /// `true` while awaiting a valid navmesh route (driver brakes and holds position rather than
    /// driving blind toward `final_goal`).
    pub awaiting_path: bool,
    /// `true` when forward probes detected unbridged fatal water along the predicted path.
    pub water_ahead: bool,
    /// Suggested forward-frame steering direction (`-127..=127`) away from detected water.
    pub water_steer_away: i8,
}

/// Synthesized per-tick driving outputs for a bot in seat 0 (`Driver` or `DriverGunner`).
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleDriveOutput {
    /// Protocol 84 [`UserCmd`] carrying `forward_move`, `right_move`, `up_move`, and aim angles.
    pub cmd: UserCmd,
    /// Equivalent [`VehicleMoveInput`] for direct `bg_vmove` simulation or unit tests.
    pub vmove_input: VehicleMoveInput,
    /// `true` while executing a reverse-turn unstuck maneuver or water escape.
    pub reversing_unstuck: bool,
    /// `true` while parked at Tank hull-down standoff, awaiting a path, or Transport Truck
    /// passenger pickup/dropoff.
    pub holding_position: bool,
    /// `true` when a Transport Truck reached frontline cover and passengers should dismount.
    pub dismount_passengers: bool,
    /// `true` while reversing to bring a waypoint inside the minimum turning circle or behind the
    /// hull back into reach.
    pub turning_around: bool,
    /// `true` on the tick a progress window closed without progress, repeated stalls occurred, or
    /// a water hazard was entered: the caller should plan a fresh path.
    pub replan_requested: bool,
    /// `true` when the driver sounds the horn (`+attack` from an unarmed driver seat) to call
    /// nearby allies aboard during a pickup pause.
    pub sound_horn: bool,
}

/// Synthesizes physics-true `bg_vmove` throttle, steering, braking, slope-aware climb control,
/// Tank standoff holding, Transport Truck ferry/dismount, and reverse-turn unstuck inputs.
///
/// Convenience wrapper around [`step_vehicle_driver_with_context`] with default (clear) local
/// sensor context.
#[allow(clippy::too_many_arguments)]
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
    step_vehicle_driver_with_context(
        state,
        vehicle,
        server_time_ms,
        dt_ms,
        next_waypoint,
        final_goal,
        enemy_visible,
        nearby_allies,
        desired_aim_angles,
        fire_main_cannon,
        VehicleDriveContext::default(),
    )
}

/// Full vehicle driver controller incorporating Pure Pursuit steering, anticipatory corner
/// braking, local obstacle/vehicle/ally avoidance, water escape, and mode-switch hysteresis.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn step_vehicle_driver_with_context(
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
    ctx: VehicleDriveContext,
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

    // Troop transport pickup pause for nearby unseated allies. Once the grace period is over,
    // only allies boarding or walking toward the hull keep it waiting; after a pause the driver
    // must cover some ground before it stops again.
    if let Some(done_at) = state.pickup_done_pos {
        let since_pause = Vec2::new(origin.x - done_at.x, origin.y - done_at.y).length();
        if since_pause >= TRUCK_PICKUP_REARM_DIST {
            state.pickup_done_pos = None;
            state.pickup_pause_ms = 0;
        }
    }
    let speed_ok_for_pickup = state.pickup_pausing
        || vehicle.move_state.forward_speed().abs() <= VEHICLE_PICKUP_MAX_START_SPEED;
    let pickup_allowed = state.pickup_done_pos.is_none()
        && speed_ok_for_pickup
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

    // Combat armor standoff hysteresis: once parked in range with an enemy visible, hold briefly
    // across 10 Hz perception flickers so the tank doesn't lurch-brake-lurch.
    let is_combat_armor =
        vehicle.has_main_cannon() || (vehicle.is_tracked() && vehicle.has_top_mg());
    if is_combat_armor
        && enemy_visible
        && (TANK_STANDOFF_MIN..=TANK_STANDOFF_MAX).contains(&dist_to_goal)
    {
        state.standoff_hold_ms = TANK_STANDOFF_HYSTERESIS_MS;
    } else if !is_combat_armor
        || !(TANK_STANDOFF_MIN - 64.0..=TANK_STANDOFF_MAX + 64.0).contains(&dist_to_goal)
    {
        state.standoff_hold_ms = 0;
        state.standoff_pivoting = false;
    } else {
        state.standoff_hold_ms = state.standoff_hold_ms.saturating_sub(dt_ms);
        if state.standoff_hold_ms == 0 {
            state.standoff_pivoting = false;
        }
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
    } else if ctx.awaiting_path {
        // Hold with brakes while waiting for A* rather than driving straight across walls/rivers
        // toward `final_goal`.
        state.stalled_ms = 0;
        state.turnaround_ms = 0;
        state.water_escape_ms = 0;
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
    } else if state.standoff_hold_ms > 0 {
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
        if spec.tracked {
            if !state.standoff_pivoting && yaw_err.abs() > 16.0 {
                state.standoff_pivoting = true;
            } else if state.standoff_pivoting && yaw_err.abs() < 6.0 {
                state.standoff_pivoting = false;
            }
        } else {
            state.standoff_pivoting = false;
        }
        if state.standoff_pivoting {
            let pivot_steer = (-yaw_err / 24.0).clamp(-1.0, 1.0);
            right_move = (pivot_steer * 127.0).round().clamp(-127.0, 127.0) as i8;
        } else {
            up_move = -127;
        }
        holding_position = true;
    } else {
        let fwd_speed = vehicle.move_state.forward_speed();
        // Wheeled `bg_vmove` steering flips while rolling backwards: keep `right_move` turning
        // the nose the intended way whichever direction the hull is actually moving.
        let steer_dir: f32 = if spec.tracked || fwd_speed >= -1.0 {
            1.0
        } else {
            -1.0
        };

        // Keep turning until the hull clears the trunk. Otherwise the very first clear
        // probe lets pursuit steer straight back into the same obstacle.
        state.obstacle_hold_ms = state.obstacle_hold_ms.saturating_sub(dt_ms);
        if ctx.obstacle_turn != 0 {
            state.obstacle_turn = ctx.obstacle_turn.signum();
            state.obstacle_hold_ms = 350;
        } else if state.obstacle_hold_ms == 0 || ctx.water_ahead {
            state.obstacle_turn = 0;
        }

        // Water hazard escape: trigger a single replan on entry and back away smoothly without
        // wiping the path every tick or steering the nose into the river in reverse.
        if ctx.water_ahead && state.water_escape_ms == 0 {
            replan_requested = true;
            state.turnaround_ms = 0;
            state.reverse_remaining_ms = 0;
            if !ctx.rear_blocked {
                state.water_escape_ms = VEHICLE_WATER_ESCAPE_MS;
                state.water_escape_steer = if ctx.water_steer_away == 0 {
                    127
                } else {
                    ctx.water_steer_away
                };
            }
        }

        // Active navigation: track forward progress and trigger reverse-turn unstuck on stall.
        if state.water_escape_ms == 0 {
            let moved = state.last_progress_pos.map_or(f32::INFINITY, |prev| {
                Vec2::new(origin.x - prev.x, origin.y - prev.y).length()
            });
            if moved >= 18.0 {
                state.last_progress_pos = Some(origin);
                state.stalled_ms = 0;
                if let Some(anchor) = state.stall_anchor
                    && Vec2::new(origin.x - anchor.x, origin.y - anchor.y).length()
                        >= VEHICLE_STALL_CLEAR_DIST
                {
                    state.stall_anchor = None;
                    state.consecutive_stalls = 0;
                }
            } else if state.reverse_remaining_ms == 0 {
                state.stalled_ms = state.stalled_ms.saturating_add(dt_ms);
                if state.stalled_ms >= VEHICLE_STUCK_TRIGGER_MS {
                    state.stalled_ms = 0;
                    if state.stall_anchor.is_none() {
                        state.stall_anchor = Some(origin);
                    }
                    state.consecutive_stalls = state.consecutive_stalls.saturating_add(1);
                    if state.consecutive_stalls >= 2 {
                        replan_requested = true;
                    }
                    if state.consecutive_stalls >= VEHICLE_CONSECUTIVE_STALL_ABANDON {
                        state.abandon = true;
                    }
                    state.reverse_steer_sign = if state.obstacle_turn != 0 {
                        if spec.tracked {
                            state.obstacle_turn
                        } else {
                            -state.obstacle_turn
                        }
                    } else if ctx.clear_reverse_steer != 0 {
                        ctx.clear_reverse_steer.signum()
                    } else if state.reverse_steer_sign >= 0 {
                        -1
                    } else {
                        1
                    };
                    if !ctx.rear_blocked {
                        state.reverse_remaining_ms = VEHICLE_REVERSE_MANEUVER_MS;
                    } else {
                        replan_requested = true;
                    }
                }
            }
        }

        let to_wp = Vec2::new(next_waypoint.x - origin.x, next_waypoint.y - origin.y);
        let wp_dist = to_wp.length();
        let target_yaw = to_wp.y.atan2(to_wp.x).to_degrees();
        // Positive `yaw_err` means waypoint is to the LEFT; `bg_vmove` `right_move > 0`
        // turns RIGHT (decreasing Z-up yaw) while moving forward.
        let yaw_err = shortest_deg_delta(hull_yaw, target_yaw);
        let abs_err = yaw_err.abs();
        let toward: f32 = if yaw_err > 0.0 { -1.0 } else { 1.0 };

        let arc_radius = forward_arc_radius_to(origin, hull_yaw, next_waypoint);
        let min_radius = vehicle_turn_radius_at_speed(spec, 0.0);

        // A waypoint inside the minimum turning circle or deep in the rear hemisphere can't be
        // reached cleanly driving forward: back out until it lies ahead and outside the turning
        // circle (requiring `abs_err < 75°` prevents premature exit when `sin(bearing) -> 0`
        // behind the hull).
        if state.turnaround_ms > 0
            && (wp_dist <= 16.0
                || ctx.rear_blocked
                || (abs_err < 75.0 && arc_radius >= min_radius * VEHICLE_TURNAROUND_EXIT_MARGIN))
        {
            state.turnaround_ms = 0;
        }
        if state.turnaround_ms == 0
            && state.water_escape_ms == 0
            && !spec.tracked
            && !ctx.rear_blocked
            && wp_dist > 16.0
            && ((min_radius.is_finite() && arc_radius < min_radius) || abs_err > 125.0)
        {
            state.turnaround_ms = VEHICLE_TURNAROUND_MAX_MS;
            state.turnaround_steer_sign = if yaw_err >= 0.0 { -1 } else { 1 };
        }

        if state.water_escape_ms > 0 {
            state.water_escape_ms = state.water_escape_ms.saturating_sub(dt_ms);
            if ctx.rear_blocked {
                state.water_escape_ms = 0;
                forward_move = 0;
                up_move = -127;
            } else {
                forward_move = -127;
                right_move = (f32::from(state.water_escape_steer) * steer_dir)
                    .round()
                    .clamp(-127.0, 127.0) as i8;
                reversing_unstuck = true;
            }
        } else if ctx.water_ahead && ctx.rear_blocked {
            forward_move = 0;
            up_move = -127;
        } else if state.reverse_remaining_ms > 0 {
            if ctx.rear_blocked {
                state.reverse_remaining_ms = 0;
                forward_move = 0;
                up_move = -127;
                replan_requested = true;
            } else {
                state.reverse_remaining_ms = state.reverse_remaining_ms.saturating_sub(dt_ms);
                forward_move = -127;
                right_move = state.reverse_steer_sign.saturating_mul(127);
                reversing_unstuck = true;
            }
        } else if wp_dist > 16.0 {
            // Steep slope awareness: keep full throttle and gentler steering near climb limit.
            let min_normal_z = (spec.max_climb_deg * 0.72).to_radians().cos();
            let on_steep_slope = vehicle.move_state.ground_normal.z < min_normal_z;

            if spec.tracked {
                if !state.tank_pivoting && abs_err > 55.0 {
                    state.tank_pivoting = true;
                } else if state.tank_pivoting && abs_err < 25.0 {
                    state.tank_pivoting = false;
                }
            } else {
                state.tank_pivoting = false;
            }

            if state.turnaround_ms > 0 {
                state.turnaround_ms = state.turnaround_ms.saturating_sub(dt_ms);
                // Brake hard while still rolling forward so the turnaround starts cleanly, then
                // reverse steadily; latch steering sign near ±180° to prevent wrap chatter.
                forward_move = if fwd_speed > 12.0 { -127 } else { -96 };
                let turn_toward = if abs_err > 155.0 {
                    f32::from(state.turnaround_steer_sign)
                } else {
                    toward
                };
                right_move = (turn_toward * steer_dir * 127.0)
                    .round()
                    .clamp(-127.0, 127.0) as i8;
                turning_around = true;
            } else if state.tank_pivoting {
                // Tracked Tank neutral-steer toward sharp waypoint turns (with hysteresis).
                forward_move = if fwd_speed > 35.0 { -127 } else { 0 };
                let steer = (-yaw_err / 32.0).clamp(-1.0, 1.0);
                right_move = (steer * 127.0).round().clamp(-127.0, 127.0) as i8;
            } else {
                let omega = spec.turn_rate_deg_per_sec.to_radians();
                let steer_scale = if on_steep_slope { 65.0 } else { 40.0 };
                let bias = if ctx.obstacle_steer_bias.is_finite() {
                    ctx.obstacle_steer_bias.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let steer_heading = if abs_err < 1.5 && bias.abs() < 0.01 {
                    0.0
                } else {
                    -yaw_err / steer_scale
                };
                // Pure Pursuit curvature steering for wheeled hulls at speed eliminates high-speed
                // proportional weaving; blended with heading error at low speed for crisp turn-in.
                let use_pp = !spec.tracked && abs_err < 90.0 && omega > 1e-3 && wp_dist > 32.0;
                let steer_pp = if use_pp {
                    let v_eff = fwd_speed.abs().max(WHEELED_FULL_STEER_SPEED);
                    let kappa = 2.0 * yaw_err.to_radians().sin() / wp_dist;
                    -(v_eff * kappa / omega)
                } else {
                    steer_heading
                };
                let pp_weight = if spec.tracked {
                    0.0
                } else {
                    ((fwd_speed.abs() - 80.0) / 160.0).clamp(0.0, 0.75)
                };
                let base_steer = steer_heading * (1.0 - pp_weight) + steer_pp * pp_weight;
                let mut steer = (base_steer + bias * 1.15).clamp(-1.0, 1.0);
                if state.obstacle_turn != 0 {
                    let turn = f32::from(state.obstacle_turn);
                    if ctx.obstacle_turn != 0 {
                        steer = turn * (steer * turn).max(0.7);
                    } else if bias * turn >= 0.0 {
                        // Ease off after clearing the obstacle, without immediately
                        // countersteering toward a waypoint hidden behind it.
                        steer = turn * (steer * turn).max(0.25);
                    }
                }
                let steer = steer * steer_dir;
                right_move = (steer * 127.0).round().clamp(-127.0, 127.0) as i8;

                // Govern target speed from (1) current arc radius + rear-hemisphere cap, (2)
                // anticipatory braking for upcoming sharp corners, (3) goal arrival deceleration,
                // and (4) frontal obstacle clearance.
                let mut target_speed = spec.max_forward_speed;
                if abs_err >= 90.0 {
                    target_speed = target_speed.min(VEHICLE_TURN_SPEED_FLOOR);
                } else if arc_radius.is_finite() && omega > 1e-3 {
                    let cap = (arc_radius * omega * VEHICLE_TURN_SPEED_MARGIN)
                        .max(VEHICLE_TURN_SPEED_FLOOR);
                    target_speed = target_speed.min(cap);
                }
                if let Some((corner_dist, corner_deg)) = ctx.upcoming_corner
                    && corner_dist.is_finite()
                    && corner_deg.is_finite()
                    && corner_deg > 20.0
                {
                    let turn_frac = ((corner_deg - 20.0) / 70.0).clamp(0.0, 1.0);
                    let v_corner = spec.max_forward_speed
                        - (spec.max_forward_speed - VEHICLE_TURN_SPEED_FLOOR) * turn_frac;
                    let decel = (spec.brake_decel * 0.65).max(120.0);
                    let brake_d = (corner_dist - 48.0).max(0.0);
                    let v_approach = (v_corner * v_corner + 2.0 * decel * brake_d).sqrt();
                    target_speed = target_speed.min(v_approach);
                }
                if !on_steep_slope && dist_to_goal < 320.0 {
                    let v_arrive = (dist_to_goal * 0.85).max(VEHICLE_TURN_SPEED_FLOOR);
                    target_speed = target_speed.min(v_arrive);
                }
                if let Some(obs_cap) = ctx.obstacle_speed_cap
                    && obs_cap.is_finite()
                {
                    target_speed = target_speed.min(obs_cap.max(0.0));
                }

                // Smooth proportional throttle/brake (with a coast deadband) avoids bang-bang
                // `-127 / +127` suspension bucking on curves.
                let speed_err = target_speed - fwd_speed;
                if target_speed <= 5.0 && fwd_speed.abs() < 25.0 {
                    forward_move = 0;
                    up_move = -127;
                } else if speed_err >= 0.0 {
                    let mut throttle = if on_steep_slope {
                        1.0
                    } else {
                        (speed_err / 90.0).clamp(0.18, 1.0)
                    };
                    if !on_steep_slope && abs_err > 45.0 {
                        throttle = throttle.min(0.60);
                    }
                    forward_move = (throttle * 127.0).round().clamp(0.0, 127.0) as i8;
                } else {
                    let overspeed = -speed_err;
                    if overspeed <= 18.0 {
                        forward_move = 0;
                    } else {
                        let brake = ((overspeed - 18.0) / 120.0).clamp(0.15, 1.0);
                        forward_move = (-brake * 127.0).round().clamp(-127.0, 0.0) as i8;
                    }
                }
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
                let steer = (-yaw_err / 24.0).clamp(-1.0, 1.0);
                right_move = (steer * 127.0).round().clamp(-127.0, 127.0) as i8;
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
