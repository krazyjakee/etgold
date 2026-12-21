//! Multi-crew vehicle AI for native `etgold-server` bots: Tank & Transport Truck discovery,
//! boarding, human co-crewing, `bg_vmove` driving with road-preferred pathing and reverse-turn
//! unstuck, main cannon / top MG gunning, infantry anti-armor weapon bias, oriented hull-perimeter
//! Engineer repair, and survival bailout.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

mod boarding;
mod combat;
mod driver;

use std::sync::Arc;

use etgold_physics::{
    DynamicVehicleSpec, OrientedBox, SeatRole, VehicleClass, VehicleDefId, VehicleMoveState,
    VehicleType,
};
use glam::{Vec2, Vec3};

pub use self::boarding::{
    VehicleBoardDecision, ally_heading_for_vehicle, select_vehicle_to_board,
    select_vehicle_to_board_indexed, select_waiting_ride, select_waiting_ride_indexed,
    should_truck_pause_for_allies,
};
pub use self::combat::{
    AntiArmorDecision, BailoutReason, VehicleAimSolution, VehicleRepairDirective,
    compute_tank_cannon_aim, compute_tank_top_mg_aim, evaluate_infantry_vs_vehicle,
    find_vehicle_repair_directive, find_vehicle_repair_directive_indexed, should_bail_out,
};
pub use self::driver::{
    VehicleDriveContext, VehicleDriveOutput, VehicleDriverState, forward_arc_radius_to,
    step_vehicle_driver, step_vehicle_driver_with_context, vehicle_path_filter_for_spec,
    vehicle_turn_radius_at_speed, waypoint_inside_min_turn_circle,
};
use crate::interest::EntityTeam;

/// Minimum hull clearance radius (Quake units) for Tank navmesh routing.
/// Sized so 3-cell (~200u) bridge lanes on 64u-cell terrain worlds (`18 + 64 = 82u`) stay passable
/// while narrow doorways and footbridges (`18u`) remain excluded.
pub const TANK_NAV_CLEARANCE: f32 = 80.0;

/// Minimum hull clearance radius (Quake units) for Transport Truck navmesh routing.
pub const TRUCK_NAV_CLEARANCE: f32 = 72.0;

/// Maximum duration (ms) a bot Transport Truck driver pauses to let nearby allies board.
pub const TRUCK_PICKUP_PAUSE_MS: u32 = 2_000;

/// Radius (Quake units) within which an unseated ally triggers a brief Transport Truck pickup
/// pause.
pub const TRUCK_PICKUP_RADIUS: f32 = 200.0;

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

/// Active-driving time (ms) over which a bot driver must make progress toward its goal.
pub const VEHICLE_PROGRESS_WINDOW_MS: u32 = 8_000;

/// Decrease in distance to the final goal (Quake units) that counts as progress in one window.
pub const VEHICLE_PROGRESS_GOAL_EPS: f32 = 192.0;

/// Minimum net hull displacement (Quake units) across one window that counts as progress even
/// when the goal distance doesn't shrink (winding roads). Orbiting a waypoint never gets this
/// far from where the window started.
pub const VEHICLE_PROGRESS_MIN_DISPLACEMENT: f32 = 640.0;

/// Consecutive no-progress windows after which a bot driver abandons the vehicle (each earlier
/// window requests a fresh path instead).
pub const VEHICLE_NO_PROGRESS_ABANDON_STRIKES: u8 = 3;

/// For the first part of a pickup pause every nearby ally counts (bots need a tactical tick to
/// decide to ride); after that only allies close to or heading for the vehicle keep it waiting.
pub const TRUCK_PICKUP_GRACE_MS: u32 = 700;

/// Pickup-pause time (ms) at which a still-waiting bot driver sounds the horn a second time.
pub const TRUCK_PICKUP_REHONK_MS: u32 = 1_400;

/// Distance (Quake units) a bot driver must cover after a pickup pause before it pauses again.
pub const TRUCK_PICKUP_REARM_DIST: f32 = 4_000.0;

/// Maximum hull speed (Quake units/sec) at which a bot driver will initiate a new convenient
/// passenger pickup pause; faster cruising vehicles keep rolling to their objective.
pub const VEHICLE_PICKUP_MAX_START_SPEED: f32 = 260.0;

/// Crewed vehicles slower than this (Quake units/sec) count as waiting for passengers.
pub const WAITING_VEHICLE_MAX_SPEED: f32 = 50.0;

/// Infantry bots only take a ride on a waiting vehicle when their travel goal is at least this
/// far away (Quake units).
pub const WAITING_RIDE_MIN_GOAL_DIST: f32 = 1_200.0;

/// Hull-surface distance (Quake units) within which infantry bots notice a waiting vehicle.
pub const WAITING_RIDE_SEARCH_DIST: f32 = TRUCK_PICKUP_RADIUS + 40.0;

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
    /// passenger seat is open: a ride infantry can climb into.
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

#[cfg(test)]
mod tests;
