//! Owned runtime vehicle specs (`DynamicVehicleSpec`) and muzzle helpers derived from definitions.

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

use super::schema::{
    VehicleBuoyancyDef, VehicleDamageMultipliers, VehicleDefinition, VehicleWeaponFireMode,
    default_mass_kg,
};
use super::{DEFAULT_BURST_INTERVAL_MS, DEFAULT_TOP_MG_SLEW_DEG_PER_SEC, VehicleClass};
use crate::clipmap::angle_vectors;
use crate::vehicle::chassis::{ChassisSpecRef, SeatPitchRange};
use crate::vehicle::{
    SeatRole, VEHICLE_CHASE_CAM_PITCH_MIN_DEG, VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT,
    VehicleMoveState, VehicleSpec, VehicleType, normalize_deg_360, shortest_deg_delta,
    vehicle_cannon_muzzle_with_spec, vehicle_local_to_world, vehicle_top_mg_muzzle_with_spec,
    vehicle_world_bounds_with_spec,
};

/// Owned runtime seat specification produced by [`to_vehicle_spec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicSeatSpec {
    /// Zero-based seat index (`0..MAX_VEHICLE_SEATS`).
    pub index: u8,
    /// Human-readable HUD label.
    pub label: String,
    /// Crew role governing input routing and weapon control.
    pub role: SeatRole,
    /// glTF / MD3 attachment tag name.
    pub tag_name: String,
    /// Anchor offset in local hull Z-up coordinates.
    pub local_offset: Vec3,
    /// First-person eye offset relative to [`Self::local_offset`].
    pub eye_offset: Vec3,
    /// `true` if externally visible and targetable.
    pub exposed: bool,
    /// `true` if rotating with the main turret yaw.
    pub attached_to_turret: bool,
    /// `true` if personal infantry weapons can be fired from this seat.
    pub can_fire_personal_weapon: bool,
    /// Optional mounted weapon slot name (`"main_cannon"`, `"top_mg"`).
    pub weapon_slot: Option<String>,
    /// Minimum pitch in id Tech 3 degrees (negative = UP).
    pub pitch_min_deg: f32,
    /// Maximum pitch in id Tech 3 degrees (positive = DOWN).
    pub pitch_max_deg: f32,
    /// Optional minimum relative yaw arc limit in degrees.
    pub yaw_min_deg: Option<f32>,
    /// Optional maximum relative yaw arc limit in degrees.
    pub yaw_max_deg: Option<f32>,
    /// Preferred disembark offset in local hull Z-up coordinates.
    pub exit_local_offset: Vec3,
}

impl DynamicSeatSpec {
    /// Match the server's input routing. A mounted slot takes priority over personal fire.
    #[must_use]
    pub fn uses_personal_weapon(&self) -> bool {
        self.role == SeatRole::Passenger
            && self.weapon_slot.is_none()
            && self.can_fire_personal_weapon
    }
}

/// Resolved runtime specification for a mounted vehicle weapon slot (`main_cannon`, `top_mg`, or
/// `[[weapons.custom]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicVehicleWeaponSpec {
    /// Weapon slot identifier (e.g. `"main_cannon"`, `"top_mg"`, `"rocket_pod"`).
    pub slot: String,
    /// Optional reference W:ET weapon profile name.
    pub weapon_ref: Option<String>,
    /// Ballistic projectile vs instant hitscan firing mode.
    pub fire_mode: VehicleWeaponFireMode,
    /// Local pivot offset relative to hull (or turret when seat is `attached_to_turret`).
    pub pivot_offset: Vec3,
    /// Muzzle offset relative to [`Self::pivot_offset`] along aim axes.
    pub muzzle_offset: Vec3,
    /// Optional glTF/MD3 muzzle tag name.
    pub muzzle_tag: Option<String>,
    /// Traverse slew rate (degrees/sec).
    pub slew_deg_per_sec: f32,
    /// Direct hit damage per round or projectile.
    pub damage: i32,
    /// Effective shot/burst cooldown interval in milliseconds.
    pub fire_interval_ms: i32,
    /// Projectile muzzle speed in Quake units/sec (`0.0` for hitscan).
    pub projectile_speed: f32,
    /// Gravity multiplier for ballistic arc (`0.0` = linear, `1.0` = standard 800 u/s²).
    pub gravity_scale: f32,
    /// Explosive splash radius in Quake units (`0.0` = direct hit only).
    pub splash_radius: f32,
    /// Peak explosive splash damage (`0` when `splash_radius <= 0.0`).
    pub splash_damage: i32,
    /// Rounds fired per burst (`1..=12`).
    pub burst_count: u8,
    /// Delay between rounds within a burst in milliseconds.
    pub burst_interval_ms: i32,
    /// Magazine/salvo size before `reload_ms` triggers (`0` = unlimited).
    pub clip_size: u16,
    /// Reload duration in milliseconds when clip empties (or cannon cooldown).
    pub reload_ms: i32,
    /// Random angular spread cone half-angle in degrees (`0.0` = pinpoint).
    pub spread_deg: f32,
    /// Heat added per shot (`0` = no overheat).
    pub heat_per_shot: u8,
    /// Heat cooled per second.
    pub cool_per_sec: f32,
    /// Optional VFS `.wav` / `.ogg` fire sound override.
    pub fire_sound: Option<String>,
}

/// Owned runtime physics and gameplay specification converted from any [`VehicleDefinition`].
///
/// Mirrors every field of [`VehicleSpec`] without requiring `'static` borrows, allowing custom
/// map-loaded vehicles to execute the exact same deterministic [`crate::vehicle::vmove_with_spec`]
/// code path as [`crate::vehicle::TANK_SPEC`] and [`crate::vehicle::TRANSPORT_TRUCK_SPEC`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicVehicleSpec {
    /// Canonical lowercase vehicle name (e.g. `"tank"`, `"willys_jeep"`).
    pub name: String,
    /// Display name for HUD and kill feed.
    pub display_name: String,
    /// Drivetrain mobility class (`Tracked` or `Wheeled`).
    pub class: VehicleClass,
    /// Legacy built-in archetype if this definition represents a built-in vehicle or declares
    /// `archetype` (e.g. the stock team tanks/trucks inherit `tank` / `transport_truck` rules).
    pub legacy_vehicle_type: Option<VehicleType>,
    /// Primary LOD0 model VFS path.
    pub model_path: String,
    /// Distant / Low-tier LOD1 model VFS path (falls back to `model_path` when omitted).
    pub lod1_model_path: String,
    /// Local oriented collision hull minimum in Z-up Quake units.
    pub hull_mins: Vec3,
    /// Local oriented collision hull maximum in Z-up Quake units.
    pub hull_maxs: Vec3,
    /// Vehicle mass in kilograms.
    pub mass_kg: f32,
    /// Chassis ground clearance above the wheel contact plane.
    pub ground_clearance: f32,
    /// Local `z` of the main deck outside the superstructure.
    pub deck_height: f32,
    /// Half-length of the superstructure/turret block (`0.0` = none).
    pub superstructure_half_length: f32,
    /// Wheel / road-wheel suspension contact probes in local hull space (`x` forward, `y` left).
    pub suspension_probes: Vec<Vec2>,
    /// Rest spring compression (Quake units).
    pub suspension_sag: f32,
    /// Upward wheel travel above rest plane (Quake units).
    pub suspension_travel: f32,
    /// Downward wheel droop below rest plane (Quake units).
    pub suspension_droop: f32,
    /// Heave damping ratio.
    pub suspension_damping: f32,
    /// Hull pitch/roll convergence rate (1/s).
    pub tilt_rate: f32,
    /// Body pitch in degrees per `1 g` of longitudinal acceleration.
    pub body_pitch_per_g: f32,
    /// Body roll in degrees per `1 g` of cornering acceleration.
    pub body_roll_per_g: f32,
    /// Steepest climbable slope in degrees.
    pub max_climb_deg: f32,
    /// Maximum hull hit points (`1..=1023`).
    pub max_health: i32,
    /// Per-damage-class scaling multipliers.
    pub damage_multipliers: VehicleDamageMultipliers,
    /// Maximum forward speed (Quake units/sec).
    pub max_forward_speed: f32,
    /// Maximum reverse speed (Quake units/sec).
    pub max_reverse_speed: f32,
    /// Forward/reverse throttle acceleration (Quake units/sec²).
    pub acceleration: f32,
    /// Active braking deceleration (Quake units/sec²).
    pub brake_decel: f32,
    /// Passive rolling drag decay (1/sec).
    pub rolling_drag: f32,
    /// Lateral grip decay (1/sec).
    pub lateral_grip: f32,
    /// `true` for tracked neutral-steer vehicles; `false` for wheeled Ackermann steering.
    pub tracked: bool,
    /// Maximum hull turn rate (degrees/sec).
    pub turn_rate_deg_per_sec: f32,
    /// Maximum visual front-wheel steering deflection (degrees).
    pub max_steer_angle_deg: f32,
    /// Wheel / drive-sprocket radius (Quake units).
    pub wheel_radius: f32,
    /// Maximum step/curb climb height (Quake units).
    pub step_height: f32,
    /// Main turret slew rate (degrees/sec; `0.0` if no main turret).
    pub turret_slew_deg_per_sec: f32,
    /// Main turret pivot offset in local hull Z-up coordinates.
    pub turret_pivot_local: Vec3,
    /// Main cannon muzzle offset relative to [`Self::turret_pivot_local`].
    pub cannon_muzzle_offset: Vec3,
    /// Main cannon reload cooldown in milliseconds (`0` if no cannon).
    pub main_cannon_reload_ms: i32,
    /// Direct hit + peak splash damage for the main cannon shell.
    pub main_cannon_damage: i32,
    /// Main cannon explosive splash radius in Quake units.
    pub main_cannon_splash_radius: f32,
    /// Main cannon shell travel speed in Quake units/sec.
    pub main_cannon_speed: f32,
    /// Top-mounted MG pivot offset relative to [`Self::turret_pivot_local`].
    pub top_mg_pivot_offset: Vec3,
    /// Top-mounted MG fire interval in milliseconds (`0` if no top MG).
    pub top_mg_fire_interval_ms: i32,
    /// Top-mounted MG per-bullet hitscan damage.
    pub top_mg_damage: i32,
    /// Heat added per top-MG shot (`0..=255`).
    pub top_mg_heat_per_shot: u8,
    /// Heat cooled per second on the top MG.
    pub top_mg_cool_per_sec: f32,
    /// Top-mounted MG traverse slew rate (degrees/sec).
    pub top_mg_slew_deg_per_sec: f32,
    /// Default respawn delay in milliseconds after destruction.
    pub default_respawn_ms: i32,
    /// Optional water-plane buoyancy & marine propulsion tuning (`Watercraft` / `Amphibious`).
    pub buoyancy: Option<VehicleBuoyancyDef>,
    /// Custom or extended data-driven weapon specifications (`[[weapons.custom]]` and extended
    /// `main_cannon` / `top_mg` overrides).
    pub custom_weapons: Vec<DynamicVehicleWeaponSpec>,
    /// Seat specifications (`1..=MAX_VEHICLE_SEATS`).
    pub seats: Vec<DynamicSeatSpec>,
}

impl DynamicVehicleSpec {
    /// Convert a static built-in [`VehicleSpec`] into a [`DynamicVehicleSpec`].
    #[must_use]
    pub fn from_static(spec: &VehicleSpec) -> Self {
        let name = spec.vehicle_type.as_str().to_owned();
        let class = if spec.tracked {
            VehicleClass::Tracked
        } else {
            VehicleClass::Wheeled
        };
        let seats = spec
            .seats
            .iter()
            .map(|s| DynamicSeatSpec {
                index: s.index,
                label: s.label.to_owned(),
                role: s.role,
                tag_name: s.tag_name.to_owned(),
                local_offset: s.local_offset,
                eye_offset: s.eye_offset,
                exposed: s.exposed,
                attached_to_turret: s.attached_to_turret,
                can_fire_personal_weapon: s.can_fire_personal_weapon,
                weapon_slot: match s.role {
                    SeatRole::DriverGunner => Some("main_cannon".to_owned()),
                    SeatRole::Gunner => Some("top_mg".to_owned()),
                    SeatRole::Driver | SeatRole::Passenger => None,
                },
                pitch_min_deg: s.pitch_min_deg,
                pitch_max_deg: s.pitch_max_deg,
                yaw_min_deg: None,
                yaw_max_deg: None,
                exit_local_offset: s.exit_local_offset,
            })
            .collect();
        Self {
            name,
            display_name: spec.display_name.to_owned(),
            class,
            legacy_vehicle_type: Some(spec.vehicle_type),
            model_path: spec.model_path.to_owned(),
            lod1_model_path: spec.lod1_model_path.to_owned(),
            hull_mins: spec.hull_mins,
            hull_maxs: spec.hull_maxs,
            mass_kg: default_mass_kg(),
            ground_clearance: spec.ground_clearance,
            deck_height: spec.deck_height,
            superstructure_half_length: spec.superstructure_half_length,
            suspension_probes: spec.suspension_probes.to_vec(),
            suspension_sag: spec.suspension_sag,
            suspension_travel: spec.suspension_travel,
            suspension_droop: spec.suspension_droop,
            suspension_damping: spec.suspension_damping,
            tilt_rate: spec.tilt_rate,
            body_pitch_per_g: spec.body_pitch_per_g,
            body_roll_per_g: spec.body_roll_per_g,
            max_climb_deg: spec.max_climb_deg,
            max_health: spec.max_health,
            damage_multipliers: VehicleDamageMultipliers::default(),
            max_forward_speed: spec.max_forward_speed,
            max_reverse_speed: spec.max_reverse_speed,
            acceleration: spec.acceleration,
            brake_decel: spec.brake_decel,
            rolling_drag: spec.rolling_drag,
            lateral_grip: spec.lateral_grip,
            tracked: spec.tracked,
            turn_rate_deg_per_sec: spec.turn_rate_deg_per_sec,
            max_steer_angle_deg: spec.max_steer_angle_deg,
            wheel_radius: spec.wheel_radius,
            step_height: spec.step_height,
            turret_slew_deg_per_sec: spec.turret_slew_deg_per_sec,
            turret_pivot_local: spec.turret_pivot_local,
            cannon_muzzle_offset: spec.cannon_muzzle_offset,
            main_cannon_reload_ms: spec.main_cannon_reload_ms,
            main_cannon_damage: spec.main_cannon_damage,
            main_cannon_splash_radius: spec.main_cannon_splash_radius,
            main_cannon_speed: spec.main_cannon_speed,
            top_mg_pivot_offset: spec.top_mg_pivot_offset,
            top_mg_fire_interval_ms: spec.top_mg_fire_interval_ms,
            top_mg_damage: spec.top_mg_damage,
            top_mg_heat_per_shot: spec.top_mg_heat_per_shot,
            top_mg_cool_per_sec: spec.top_mg_cool_per_sec,
            top_mg_slew_deg_per_sec: DEFAULT_TOP_MG_SLEW_DEG_PER_SEC,
            default_respawn_ms: spec.default_respawn_ms,
            buoyancy: None,
            custom_weapons: Vec::new(),
            seats,
        }
    }

    /// Use an external view for helms and enclosed cabs without a gunner optic. An authored
    /// eye can clear the front lip yet look straight into the mesh when the driver turns.
    /// Definitions reserve seat zero for the sole driver.
    #[must_use]
    pub fn requires_driver_chase_camera(&self) -> bool {
        self.seats.first().is_some_and(|seat| {
            seat.role == SeatRole::Driver && (self.class.can_float() || !seat.exposed)
        })
    }

    /// The server must include the chase viewpoint for both fixed and switchable cameras.
    #[must_use]
    pub fn allows_driver_chase_camera(&self) -> bool {
        self.tracked || self.requires_driver_chase_camera()
    }

    /// Whether the driver can switch between the chase camera and a usable first-person view.
    #[must_use]
    pub fn can_toggle_driver_camera(&self) -> bool {
        self.tracked && !self.requires_driver_chase_camera()
    }

    /// Keep the whole retracting chase arm above a closed cab or boat, including on slopes.
    /// At maximum upward look the arm descends until it leaves the hull footprint. Bound
    /// that drop using the furthest hull corner so clearance doesn't vary with camera yaw.
    #[must_use]
    pub fn clear_chase_pivot(&self, body: &VehicleMoveState, mut pivot: Vec3) -> Vec3 {
        if self.requires_driver_chase_camera() {
            let (_, top) = vehicle_world_bounds_with_spec(body, self);
            let radius = self.hull_mins.abs().max(self.hull_maxs.abs()).length()
                + (body.origin - pivot).truncate().length();
            let drop = radius * (-VEHICLE_CHASE_CAM_PITCH_MIN_DEG).to_radians().tan();
            let clearance = 2.0 * VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT;
            pivot.z = pivot.z.max(top.z + drop + clearance);
        }
        pivot
    }

    /// `true` when the top MG mount rides on the main turret rather than directly on the hull.
    #[must_use]
    pub fn top_mg_attached_to_turret(&self) -> bool {
        self.turret_slew_deg_per_sec > 0.0
            && self
                .seats
                .iter()
                .find(|s| s.role == SeatRole::Gunner)
                .is_none_or(|s| s.attached_to_turret)
    }

    /// World reference yaw (degrees) that `seats[seat_index]`'s optional
    /// `[yaw_min_deg, yaw_max_deg]` traverse arc is measured relative to.
    #[must_use]
    pub fn seat_yaw_reference_deg(&self, state: &VehicleMoveState, seat_index: u8) -> f32 {
        let is_gunner = self
            .seats
            .get(usize::from(seat_index))
            .is_some_and(|s| s.role == SeatRole::Gunner);
        if is_gunner && self.top_mg_attached_to_turret() {
            state.turret_yaw
        } else {
            state.hull_angles.y
        }
    }

    /// Resolve the runtime [`DynamicVehicleWeaponSpec`] for a named weapon `slot`
    /// (`"main_cannon"`, `"top_mg"`, or any `[[weapons.custom]]` slot).
    #[must_use]
    pub fn weapon_for_slot(&self, slot: &str) -> Option<DynamicVehicleWeaponSpec> {
        if let Some(custom) = self.custom_weapons.iter().find(|w| w.slot == slot) {
            return Some(custom.clone());
        }
        match slot {
            "main_cannon" if self.main_cannon_damage > 0 => Some(DynamicVehicleWeaponSpec {
                slot: "main_cannon".to_owned(),
                weapon_ref: None,
                fire_mode: VehicleWeaponFireMode::Projectile,
                pivot_offset: self.turret_pivot_local,
                muzzle_offset: self.cannon_muzzle_offset,
                muzzle_tag: None,
                slew_deg_per_sec: self.turret_slew_deg_per_sec,
                damage: self.main_cannon_damage,
                fire_interval_ms: self.main_cannon_reload_ms.max(50),
                projectile_speed: self.main_cannon_speed,
                gravity_scale: 1.0,
                splash_radius: self.main_cannon_splash_radius,
                splash_damage: if self.main_cannon_splash_radius > 0.0 {
                    self.main_cannon_damage
                } else {
                    0
                },
                burst_count: 1,
                burst_interval_ms: DEFAULT_BURST_INTERVAL_MS,
                clip_size: 0,
                reload_ms: self.main_cannon_reload_ms.max(50),
                spread_deg: 0.0,
                heat_per_shot: 0,
                cool_per_sec: 0.0,
                fire_sound: None,
            }),
            "top_mg" if self.top_mg_damage > 0 => Some(DynamicVehicleWeaponSpec {
                slot: "top_mg".to_owned(),
                weapon_ref: None,
                fire_mode: VehicleWeaponFireMode::Hitscan,
                pivot_offset: self.top_mg_pivot_offset,
                muzzle_offset: Vec3::new(28.0, 0.0, 0.0),
                muzzle_tag: None,
                slew_deg_per_sec: self.top_mg_slew_deg_per_sec,
                damage: self.top_mg_damage,
                fire_interval_ms: self.top_mg_fire_interval_ms.max(20),
                projectile_speed: 0.0,
                gravity_scale: 1.0,
                splash_radius: 0.0,
                splash_damage: 0,
                burst_count: 1,
                burst_interval_ms: DEFAULT_BURST_INTERVAL_MS,
                clip_size: 0,
                reload_ms: 0,
                spread_deg: 0.0,
                heat_per_shot: self.top_mg_heat_per_shot,
                cool_per_sec: self.top_mg_cool_per_sec,
                fire_sound: None,
            }),
            _ => None,
        }
    }

    /// Resolve the weapon slot name bound to `seats[seat_index]`, falling back to legacy role
    /// defaults (`DriverGunner -> "main_cannon"`, `Gunner -> "top_mg"`).
    #[must_use]
    pub fn seat_weapon_slot(&self, seat_index: u8) -> Option<&str> {
        let seat = self.seats.get(usize::from(seat_index))?;
        if let Some(slot) = seat.weapon_slot.as_deref() {
            return Some(slot);
        }
        match seat.role {
            SeatRole::DriverGunner if self.main_cannon_damage > 0 => Some("main_cannon"),
            SeatRole::Gunner if self.top_mg_damage > 0 => Some("top_mg"),
            _ => None,
        }
    }

    /// Resolve the runtime [`DynamicVehicleWeaponSpec`] controlled by `seats[seat_index]`.
    #[must_use]
    pub fn seat_weapon(&self, seat_index: u8) -> Option<DynamicVehicleWeaponSpec> {
        let slot = self.seat_weapon_slot(seat_index)?;
        self.weapon_for_slot(slot)
    }

    /// Returns `true` when `seats[seat_index]` fires through the generalized custom weapon path
    /// (`[[weapons.custom]]`, non-default extended `main_cannon`/`top_mg` parameters, or a
    /// non-legacy role-to-slot binding).
    #[must_use]
    pub fn seat_uses_custom_weapon(&self, seat_index: u8) -> bool {
        let Some(seat) = self.seats.get(usize::from(seat_index)) else {
            return false;
        };
        let Some(slot) = self.seat_weapon_slot(seat_index) else {
            return false;
        };
        if self.custom_weapons.iter().any(|w| w.slot == slot) {
            return true;
        }
        !matches!(
            (seat.role, slot),
            (SeatRole::DriverGunner, "main_cannon") | (SeatRole::Gunner, "top_mg")
        )
    }

    /// Borrow a lightweight zero-allocation view for [`crate::vehicle::chassis`].
    #[must_use]
    pub(in crate::vehicle) fn as_chassis_ref(&self) -> ChassisSpecRef<'_> {
        let driver_pitch = self.seats.first().map(|s| SeatPitchRange {
            pitch_min_deg: s.pitch_min_deg,
            pitch_max_deg: s.pitch_max_deg,
            yaw_min_deg: s.yaw_min_deg,
            yaw_max_deg: s.yaw_max_deg,
        });
        let gunner_pitch = self
            .seats
            .iter()
            .skip(1)
            .find(|s| s.role == SeatRole::Gunner)
            .or_else(|| self.seats.get(1))
            .map(|s| SeatPitchRange {
                pitch_min_deg: s.pitch_min_deg,
                pitch_max_deg: s.pitch_max_deg,
                yaw_min_deg: s.yaw_min_deg,
                yaw_max_deg: s.yaw_max_deg,
            });
        let has_gunner_custom = self
            .seats
            .iter()
            .any(|s| s.role == SeatRole::Gunner && s.weapon_slot.is_some());
        ChassisSpecRef {
            class: self.class,
            buoyancy: self.buoyancy,
            hull_mins: self.hull_mins,
            hull_maxs: self.hull_maxs,
            ground_clearance: self.ground_clearance,
            deck_height: self.deck_height,
            superstructure_half_length: self.superstructure_half_length,
            suspension_probes: &self.suspension_probes,
            suspension_sag: self.suspension_sag,
            suspension_travel: self.suspension_travel,
            suspension_droop: self.suspension_droop,
            suspension_damping: self.suspension_damping,
            tilt_rate: self.tilt_rate,
            body_pitch_per_g: self.body_pitch_per_g,
            body_roll_per_g: self.body_roll_per_g,
            max_climb_deg: self.max_climb_deg,
            max_forward_speed: self.max_forward_speed,
            max_reverse_speed: self.max_reverse_speed,
            acceleration: self.acceleration,
            brake_decel: self.brake_decel,
            rolling_drag: self.rolling_drag,
            lateral_grip: self.lateral_grip,
            tracked: self.tracked,
            turn_rate_deg_per_sec: self.turn_rate_deg_per_sec,
            max_steer_angle_deg: self.max_steer_angle_deg,
            wheel_radius: self.wheel_radius,
            step_height: self.step_height,
            turret_slew_deg_per_sec: self.turret_slew_deg_per_sec,
            turret_pivot_local: self.turret_pivot_local,
            has_top_mg: self.top_mg_damage > 0 || has_gunner_custom,
            top_mg_on_turret: self.top_mg_attached_to_turret(),
            top_mg_slew_deg_per_sec: self.top_mg_slew_deg_per_sec,
            driver_pitch,
            gunner_pitch,
        }
    }
}

/// Compute the world Z-up muzzle origin and unit direction for any seat's bound weapon slot,
/// respecting seat pitch/yaw traverse limits and turret attachment.
#[must_use]
pub fn vehicle_seat_weapon_muzzle_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
    seat_index: u8,
    aim_angles: Vec3,
) -> Option<(Vec3, Vec3)> {
    let seat = spec.seats.get(usize::from(seat_index))?;
    let weapon = spec.seat_weapon(seat_index)?;
    if weapon.slot == "main_cannon" && spec.main_cannon_damage > 0 {
        return vehicle_cannon_muzzle_with_spec(state, spec);
    }
    if weapon.slot == "top_mg" && spec.top_mg_damage > 0 {
        return vehicle_top_mg_muzzle_with_spec(state, spec);
    }

    let attached_turret = seat.attached_to_turret && spec.turret_slew_deg_per_sec > 0.0;
    let pivot = if attached_turret {
        let turret_world =
            vehicle_local_to_world(state.origin, state.hull_angles, spec.turret_pivot_local);
        let turret_angles = Vec3::new(state.hull_angles.x, state.turret_yaw, state.hull_angles.z);
        vehicle_local_to_world(turret_world, turret_angles, weapon.pivot_offset)
    } else {
        vehicle_local_to_world(state.origin, state.hull_angles, weapon.pivot_offset)
    };

    let base_yaw = if attached_turret {
        state.turret_yaw
    } else {
        state.hull_angles.y
    };
    let raw_pitch = if aim_angles.x.is_finite() {
        aim_angles.x
    } else {
        0.0
    };
    let raw_yaw = if aim_angles.y.is_finite() {
        aim_angles.y
    } else {
        base_yaw
    };
    let pitch = raw_pitch.clamp(seat.pitch_min_deg, seat.pitch_max_deg);
    let yaw = match (seat.yaw_min_deg, seat.yaw_max_deg) {
        (Some(lo), Some(hi)) => {
            let rel = shortest_deg_delta(base_yaw, raw_yaw).clamp(lo, hi);
            normalize_deg_360(base_yaw + rel)
        }
        _ => normalize_deg_360(raw_yaw),
    };
    let (fwd, right, up) = angle_vectors(Vec3::new(pitch, yaw, 0.0));
    let left = -right;
    let muzzle = pivot
        + fwd * weapon.muzzle_offset.x
        + left * weapon.muzzle_offset.y
        + up * weapon.muzzle_offset.z;
    let dir = fwd.normalize_or_zero();
    if muzzle.is_finite() && dir.is_finite() && dir.length_squared() > 1e-4 {
        Some((muzzle, dir))
    } else {
        None
    }
}

/// Convert any [`VehicleDefinition`] into a runtime [`DynamicVehicleSpec`] consumable by
/// [`crate::vehicle::vmove_with_spec`].
#[must_use]
pub fn to_vehicle_spec(def: &VehicleDefinition) -> DynamicVehicleSpec {
    let hull_mins = Vec3::from_array(def.hull.mins);
    let hull_maxs = Vec3::from_array(def.hull.maxs);
    let deck_height = def.hull.deck_height.unwrap_or(hull_maxs.z);
    let suspension_probes = def
        .suspension
        .probes
        .iter()
        .map(|&[x, y]| Vec2::new(x, y))
        .collect();

    let (
        turret_slew_deg_per_sec,
        turret_pivot_local,
        cannon_muzzle_offset,
        main_cannon_reload_ms,
        main_cannon_damage,
        main_cannon_splash_radius,
        main_cannon_speed,
    ) = match &def.weapons.main_cannon {
        Some(cannon) => (
            cannon.turret_slew_deg_per_sec,
            Vec3::from_array(cannon.turret_pivot_local),
            Vec3::from_array(cannon.muzzle_offset),
            cannon.reload_ms,
            cannon.damage,
            cannon.splash_radius,
            cannon.projectile_speed,
        ),
        None => (0.0, Vec3::ZERO, Vec3::ZERO, 0, 0, 0.0, 0.0),
    };

    let (
        top_mg_pivot_offset,
        top_mg_fire_interval_ms,
        top_mg_damage,
        top_mg_heat_per_shot,
        top_mg_cool_per_sec,
        top_mg_slew_deg_per_sec,
    ) = match &def.weapons.top_mg {
        Some(mg) => (
            Vec3::from_array(mg.pivot_offset),
            mg.fire_interval_ms,
            mg.damage,
            mg.heat_per_shot,
            mg.cool_per_sec,
            mg.slew_deg_per_sec,
        ),
        None => (Vec3::ZERO, 0, 0, 0, 0.0, DEFAULT_TOP_MG_SLEW_DEG_PER_SEC),
    };

    let seats = def
        .seats
        .iter()
        .enumerate()
        .map(|(idx, seat)| DynamicSeatSpec {
            index: idx as u8,
            label: seat.label.clone(),
            role: seat.role,
            tag_name: seat.attach_tag.clone(),
            local_offset: Vec3::from_array(seat.local_offset),
            eye_offset: Vec3::from_array(seat.eye_offset),
            exposed: seat.exposed,
            attached_to_turret: seat.attached_to_turret,
            can_fire_personal_weapon: seat.can_fire_personal_weapon,
            weapon_slot: seat.weapon_slot.clone(),
            pitch_min_deg: seat.pitch_min_deg,
            pitch_max_deg: seat.pitch_max_deg,
            yaw_min_deg: seat.yaw_min_deg,
            yaw_max_deg: seat.yaw_max_deg,
            exit_local_offset: Vec3::from_array(seat.exit_local_offset),
        })
        .collect();

    let mut custom_weapons = Vec::new();
    if let Some(cannon) = &def.weapons.main_cannon
        && cannon.has_extended_params()
    {
        let interval = resolve_fire_interval_ms(cannon.fire_interval_ms, cannon.rpm)
            .unwrap_or(cannon.reload_ms);
        let splash_damage = if cannon.splash_radius > 0.0 {
            cannon.splash_damage.unwrap_or(cannon.damage)
        } else {
            0
        };
        custom_weapons.push(DynamicVehicleWeaponSpec {
            slot: "main_cannon".to_owned(),
            weapon_ref: cannon.weapon_ref.clone(),
            fire_mode: cannon.fire_mode,
            pivot_offset: Vec3::from_array(cannon.turret_pivot_local),
            muzzle_offset: Vec3::from_array(cannon.muzzle_offset),
            muzzle_tag: cannon.muzzle_tag.clone(),
            slew_deg_per_sec: cannon.turret_slew_deg_per_sec,
            damage: cannon.damage,
            fire_interval_ms: interval,
            projectile_speed: cannon.projectile_speed,
            gravity_scale: cannon.gravity_scale,
            splash_radius: cannon.splash_radius,
            splash_damage,
            burst_count: cannon.burst_count,
            burst_interval_ms: cannon.burst_interval_ms,
            clip_size: cannon.clip_size,
            reload_ms: cannon.reload_ms,
            spread_deg: cannon.spread_deg,
            heat_per_shot: 0,
            cool_per_sec: 0.0,
            fire_sound: cannon.fire_sound.clone(),
        });
    }
    if let Some(mg) = &def.weapons.top_mg
        && mg.has_extended_params()
    {
        let interval = resolve_fire_interval_ms(None, mg.rpm).unwrap_or(mg.fire_interval_ms);
        let splash_damage = if mg.splash_radius > 0.0 {
            mg.splash_damage.unwrap_or(mg.damage)
        } else {
            0
        };
        custom_weapons.push(DynamicVehicleWeaponSpec {
            slot: "top_mg".to_owned(),
            weapon_ref: mg.weapon_ref.clone(),
            fire_mode: mg.fire_mode,
            pivot_offset: Vec3::from_array(mg.pivot_offset),
            muzzle_offset: Vec3::new(28.0, 0.0, 0.0),
            muzzle_tag: mg.muzzle_tag.clone(),
            slew_deg_per_sec: mg.slew_deg_per_sec,
            damage: mg.damage,
            fire_interval_ms: interval,
            projectile_speed: mg.projectile_speed,
            gravity_scale: mg.gravity_scale,
            splash_radius: mg.splash_radius,
            splash_damage,
            burst_count: mg.burst_count,
            burst_interval_ms: mg.burst_interval_ms,
            clip_size: mg.clip_size,
            reload_ms: mg.reload_ms,
            spread_deg: mg.spread_deg,
            heat_per_shot: mg.heat_per_shot,
            cool_per_sec: mg.cool_per_sec,
            fire_sound: mg.fire_sound.clone(),
        });
    }
    for custom in &def.weapons.custom {
        let interval = resolve_fire_interval_ms(custom.fire_interval_ms, custom.rpm)
            .unwrap_or(custom.reload_ms);
        let splash_damage = if custom.splash_radius > 0.0 {
            custom.splash_damage.unwrap_or(custom.damage)
        } else {
            0
        };
        custom_weapons.push(DynamicVehicleWeaponSpec {
            slot: custom.slot.clone(),
            weapon_ref: custom.weapon_ref.clone(),
            fire_mode: custom.fire_mode,
            pivot_offset: Vec3::from_array(custom.pivot_offset),
            muzzle_offset: Vec3::from_array(custom.muzzle_offset),
            muzzle_tag: custom.muzzle_tag.clone(),
            slew_deg_per_sec: custom.slew_deg_per_sec,
            damage: custom.damage,
            fire_interval_ms: interval,
            projectile_speed: custom.projectile_speed,
            gravity_scale: custom.gravity_scale,
            splash_radius: custom.splash_radius,
            splash_damage,
            burst_count: custom.burst_count,
            burst_interval_ms: custom.burst_interval_ms,
            clip_size: custom.clip_size,
            reload_ms: custom.reload_ms,
            spread_deg: custom.spread_deg,
            heat_per_shot: custom.heat_per_shot,
            cool_per_sec: custom.cool_per_sec,
            fire_sound: custom.fire_sound.clone(),
        });
    }

    let buoyancy = if def.class.can_float() {
        Some(def.buoyancy.unwrap_or_default())
    } else {
        None
    };

    let legacy_vehicle_type = match def.name.as_str() {
        "tank" => Some(VehicleType::Tank),
        "transport_truck" => Some(VehicleType::TransportTruck),
        _ => def.archetype.as_deref().and_then(VehicleType::parse),
    };

    DynamicVehicleSpec {
        name: def.name.clone(),
        display_name: def.display_name.clone(),
        class: def.class,
        legacy_vehicle_type,
        model_path: def.render.model_lod0.clone(),
        lod1_model_path: def
            .render
            .model_lod1
            .clone()
            .unwrap_or_else(|| def.render.model_lod0.clone()),
        hull_mins,
        hull_maxs,
        mass_kg: def.hull.mass_kg,
        ground_clearance: def.hull.ground_clearance,
        deck_height,
        superstructure_half_length: def.hull.superstructure_half_length,
        suspension_probes,
        suspension_sag: def.suspension.sag,
        suspension_travel: def.suspension.travel,
        suspension_droop: def.suspension.droop,
        suspension_damping: def.suspension.damping,
        tilt_rate: def.suspension.tilt_rate,
        body_pitch_per_g: def.suspension.body_pitch_per_g,
        body_roll_per_g: def.suspension.body_roll_per_g,
        max_climb_deg: def.handling.max_climb_deg,
        max_health: def.health.max_health,
        damage_multipliers: def.health.damage_multipliers,
        max_forward_speed: def.handling.max_forward_speed,
        max_reverse_speed: def.handling.max_reverse_speed,
        acceleration: def.handling.acceleration,
        brake_decel: def.handling.brake_decel,
        rolling_drag: def.handling.rolling_drag,
        lateral_grip: def.handling.lateral_grip,
        tracked: def.class.is_tracked(),
        turn_rate_deg_per_sec: def.handling.turn_rate_deg_per_sec,
        max_steer_angle_deg: def.handling.max_steer_angle_deg,
        wheel_radius: def.handling.wheel_radius,
        step_height: def.handling.step_height,
        turret_slew_deg_per_sec,
        turret_pivot_local,
        cannon_muzzle_offset,
        main_cannon_reload_ms,
        main_cannon_damage,
        main_cannon_splash_radius,
        main_cannon_speed,
        top_mg_pivot_offset,
        top_mg_fire_interval_ms,
        top_mg_damage,
        top_mg_heat_per_shot,
        top_mg_cool_per_sec,
        top_mg_slew_deg_per_sec,
        default_respawn_ms: def.health.default_respawn_ms,
        buoyancy,
        custom_weapons,
        seats,
    }
}

fn resolve_fire_interval_ms(fire_interval_ms: Option<i32>, rpm: Option<f32>) -> Option<i32> {
    if let Some(ms) = fire_interval_ms {
        return Some(ms);
    }
    rpm.filter(|r| r.is_finite() && *r > 0.0)
        .map(|r| (60_000.0 / r).round().clamp(20.0, 60_000.0) as i32)
}
