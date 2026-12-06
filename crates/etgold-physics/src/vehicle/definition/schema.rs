//! TOML schema structs and serde defaults for `.vehicle.toml` definitions.

use serde::{Deserialize, Serialize};

use super::{
    DEFAULT_BUOYANCY_DRAFT, DEFAULT_BUOYANCY_STIFFNESS, DEFAULT_BURST_INTERVAL_MS,
    DEFAULT_CUSTOM_RELOAD_MS, DEFAULT_TOP_MG_SLEW_DEG_PER_SEC, DEFAULT_WATER_ACCEL,
    DEFAULT_WATER_DRAG, DEFAULT_WATER_MAX_SPEED, DEFAULT_WATER_TURN_RATE, MAX_VEHICLE_DEF_BYTES,
    VEHICLE_DEF_SCHEMA_VERSION, VehicleClass, VehicleDefError, VehicleFaction,
    normalize_vehicle_name, spec::DynamicVehicleSpec, spec::to_vehicle_spec,
};
use crate::vehicle::{SeatRole, VehicleType};

/// `[buoyancy]` optional water-plane flotation and marine propulsion tuning for
/// [`VehicleClass::Watercraft`] and [`VehicleClass::Amphibious`] vehicles.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleBuoyancyDef {
    /// Equilibrium immersion depth of the hull bottom below the water surface (Quake units).
    #[serde(default = "default_buoyancy_draft")]
    pub draft: f32,
    /// Maximum forward speed on water (Quake units/sec).
    #[serde(default = "default_water_max_speed")]
    pub water_max_speed: f32,
    /// Marine propulsion acceleration (Quake units/sec²).
    #[serde(default = "default_water_accel")]
    pub water_accel: f32,
    /// Marine rudder/thrust turn rate (degrees/sec).
    #[serde(default = "default_water_turn_rate")]
    pub water_turn_rate: f32,
    /// Hydrodynamic drag decay (1/sec).
    #[serde(default = "default_water_drag")]
    pub water_drag: f32,
    /// Vertical buoyancy restoring spring stiffness (1/sec²).
    #[serde(default = "default_buoyancy_stiffness")]
    pub buoyancy_stiffness: f32,
}

impl Default for VehicleBuoyancyDef {
    fn default() -> Self {
        Self {
            draft: DEFAULT_BUOYANCY_DRAFT,
            water_max_speed: DEFAULT_WATER_MAX_SPEED,
            water_accel: DEFAULT_WATER_ACCEL,
            water_turn_rate: DEFAULT_WATER_TURN_RATE,
            water_drag: DEFAULT_WATER_DRAG,
            buoyancy_stiffness: DEFAULT_BUOYANCY_STIFFNESS,
        }
    }
}

/// High-level engine audio synthesis profile referenced by `[audio] engine_profile`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleAudioProfile {
    /// Heavy tracked diesel/petrol tank profile.
    Tank,
    /// Multi-gear wheeled transport truck profile.
    Truck,
    /// Generic vehicle engine profile.
    #[default]
    Generic,
}

/// Optional local-space collision sub-box inside `[hull]` (`+X` forward, `+Y` left, `+Z` up).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleHullBox {
    /// Local box minimum corner in Z-up Quake units.
    pub mins: [f32; 3],
    /// Local box maximum corner in Z-up Quake units.
    pub maxs: [f32; 3],
}

/// `[hull]` physical bounds, clearance, and mass properties in native Z-up Quake units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleHullDef {
    /// Local oriented collision hull minimum `[x, y, z]`.
    pub mins: [f32; 3],
    /// Local oriented collision hull maximum `[x, y, z]`.
    pub maxs: [f32; 3],
    /// Vehicle mass in kilograms (used for momentum/impact scaling and metadata).
    #[serde(default = "default_mass_kg")]
    pub mass_kg: f32,
    /// Chassis ground clearance above the wheel/track contact plane (`z = 0`).
    pub ground_clearance: f32,
    /// Local `z` height of the main hull deck outside the superstructure (defaults to `maxs[2]`).
    #[serde(default)]
    pub deck_height: Option<f32>,
    /// Half-length along local `x` of the raised superstructure/turret (`0.0` = none).
    #[serde(default)]
    pub superstructure_half_length: f32,
    /// Optional local collision sub-boxes for authoring validation and compound hull docs.
    #[serde(default)]
    pub collision_boxes: Vec<VehicleHullBox>,
}

/// `[handling]` drivetrain speeds, steering, grip, and climb curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleHandlingDef {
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
    /// Lateral skid grip decay (1/sec).
    pub lateral_grip: f32,
    /// Maximum hull turn rate (degrees/sec).
    pub turn_rate_deg_per_sec: f32,
    /// Maximum visual front-wheel steering deflection (degrees; `0.0` for tracked).
    #[serde(default)]
    pub max_steer_angle_deg: f32,
    /// Wheel or drive-sprocket radius (Quake units) for visual spin animation.
    pub wheel_radius: f32,
    /// Maximum step/curb climb height during hull movement (Quake units).
    pub step_height: f32,
    /// Steepest slope in degrees the drivetrain can climb and hold.
    pub max_climb_deg: f32,
}

/// `[suspension]` raycast-suspension probes and chassis body-motion tuning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleSuspensionDef {
    /// Local `[x, y]` wheel/road-wheel contact probes (`3..=8` entries, Z-up hull frame).
    pub probes: Vec<[f32; 2]>,
    /// Rest spring compression under vehicle weight (Quake units).
    pub sag: f32,
    /// Upward wheel travel above rest plane before bump stop (Quake units).
    pub travel: f32,
    /// Downward wheel droop below rest plane that still counts as ground contact (Quake units).
    pub droop: f32,
    /// Heave damping ratio (`0` = undamped, `1` = critically damped).
    pub damping: f32,
    /// Rate (1/s) at which hull pitch/roll converge onto the wheel-contact plane.
    pub tilt_rate: f32,
    /// Body pitch in degrees per `1 g` of longitudinal acceleration (dive/squat).
    #[serde(default = "default_body_pitch_per_g")]
    pub body_pitch_per_g: f32,
    /// Body roll in degrees per `1 g` of lateral cornering acceleration.
    #[serde(default = "default_body_roll_per_g")]
    pub body_roll_per_g: f32,
}

/// `[health.damage_multipliers]` per-damage-class scaling factors (`0.0` = immune).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleDamageMultipliers {
    /// Small-arms bullet multiplier (e.g. `0.0` for armoured tank, `0.25` for soft-skin truck).
    #[serde(default = "default_one")]
    pub bullet: f32,
    /// Generic explosive splash multiplier (grenades, mortar).
    #[serde(default = "default_one")]
    pub explosive: f32,
    /// Anti-tank rocket/cannon multiplier (Panzerfaust, tank shells).
    #[serde(default = "default_one")]
    pub anti_tank: f32,
    /// Satchel charge multiplier.
    #[serde(default = "default_one")]
    pub satchel: f32,
    /// Landmine multiplier.
    #[serde(default = "default_one")]
    pub landmine: f32,
    /// Airstrike multiplier.
    #[serde(default = "default_one")]
    pub airstrike: f32,
    /// Artillery multiplier.
    #[serde(default = "default_one")]
    pub artillery: f32,
    /// Flamethrower multiplier.
    #[serde(default = "default_one")]
    pub flamethrower: f32,
}

impl Default for VehicleDamageMultipliers {
    fn default() -> Self {
        Self {
            bullet: 1.0,
            explosive: 1.0,
            anti_tank: 1.0,
            satchel: 1.0,
            landmine: 1.0,
            airstrike: 1.0,
            artillery: 1.0,
            flamethrower: 1.0,
        }
    }
}

/// `[health]` hull durability, respawn timer, and damage multipliers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleHealthDef {
    /// Maximum hull hit points (`1..=1023`).
    pub max_health: i32,
    /// Default respawn delay in milliseconds after destruction.
    #[serde(default = "default_respawn_ms")]
    pub default_respawn_ms: i32,
    /// Per-damage-class scaling factors.
    #[serde(default)]
    pub damage_multipliers: VehicleDamageMultipliers,
}

/// Serde adapter accepting both `snake_case` (`"driver_gunner"`) and `PascalCase`
/// (`"DriverGunner"`) for [`SeatRole`] without altering [`SeatRole`]'s existing serde impl.
mod seat_role_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use super::SeatRole;

    pub fn serialize<S>(role: &SeatRole, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let text = match role {
            SeatRole::Driver => "driver",
            SeatRole::DriverGunner => "driver_gunner",
            SeatRole::Gunner => "gunner",
            SeatRole::Passenger => "passenger",
        };
        serializer.serialize_str(text)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<SeatRole, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "driver" => Ok(SeatRole::Driver),
            "driver_gunner" | "drivergunner" => Ok(SeatRole::DriverGunner),
            "gunner" => Ok(SeatRole::Gunner),
            "passenger" => Ok(SeatRole::Passenger),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["driver", "driver_gunner", "gunner", "passenger"],
            )),
        }
    }
}

/// One `[[seats]]` entry defining crew role, attachment, camera offset, exposure, and aim arcs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleSeatDef {
    /// Human-readable seat label shown in the HUD.
    pub label: String,
    /// Functional crew role (`"driver"`, `"driver_gunner"`, `"gunner"`, `"passenger"`).
    #[serde(with = "seat_role_serde")]
    pub role: SeatRole,
    /// glTF / MD3 attachment tag name (`tag_seat_*`).
    pub attach_tag: String,
    /// Seat anchor offset in vehicle local Z-up coordinates.
    pub local_offset: [f32; 3],
    /// First-person eye offset relative to [`Self::local_offset`] (Z-up).
    pub eye_offset: [f32; 3],
    /// `true` if the occupant is externally visible and targetable (`false` = armoured/protected).
    #[serde(default = "default_true")]
    pub exposed: bool,
    /// `true` if the seat rotates with the main turret yaw.
    #[serde(default)]
    pub attached_to_turret: bool,
    /// `true` if the occupant can fire personal infantry weapons while seated.
    #[serde(default)]
    pub can_fire_personal_weapon: bool,
    /// Optional mounted weapon slot operated by this seat (`"main_cannon"` or `"top_mg"`).
    #[serde(default)]
    pub weapon_slot: Option<String>,
    /// Minimum pitch in id Tech 3 degrees (negative = aiming UP).
    pub pitch_min_deg: f32,
    /// Maximum pitch in id Tech 3 degrees (positive = aiming DOWN).
    pub pitch_max_deg: f32,
    /// Optional minimum relative yaw limit in degrees (`None` = unrestricted 360°).
    #[serde(default)]
    pub yaw_min_deg: Option<f32>,
    /// Optional maximum relative yaw limit in degrees (`None` = unrestricted 360°).
    #[serde(default)]
    pub yaw_max_deg: Option<f32>,
    /// Preferred disembark offset in vehicle local Z-up coordinates.
    pub exit_local_offset: [f32; 3],
}

/// Ballistic or instant-hit firing model for mounted vehicle weapons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleWeaponFireMode {
    /// Instant hitscan ray trace (default for mounted MGs).
    Hitscan,
    /// Simulated projectile with optional gravity arc and explosive splash (default for cannons).
    #[default]
    Projectile,
}

/// `[weapons.main_cannon]` primary turret/ordnance weapon specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleMainCannonDef {
    /// Optional reference to an existing weapon/ordnance profile (e.g. `"tank_cannon"`,
    /// `"panzerfaust"`).
    #[serde(default)]
    pub weapon_ref: Option<String>,
    /// Firing mode (`"projectile"` or `"hitscan"`; defaults to `"projectile"`).
    #[serde(default = "default_fire_mode_projectile")]
    pub fire_mode: VehicleWeaponFireMode,
    /// Main turret slew rate in degrees/sec.
    pub turret_slew_deg_per_sec: f32,
    /// Main turret pivot offset in local hull Z-up coordinates.
    pub turret_pivot_local: [f32; 3],
    /// Cannon muzzle offset relative to [`Self::turret_pivot_local`] along turret forward.
    pub muzzle_offset: [f32; 3],
    /// Optional glTF/MD3 muzzle tag name (defaults to `"tag_muzzle_cannon"`).
    #[serde(default)]
    pub muzzle_tag: Option<String>,
    /// Reload cooldown in milliseconds.
    pub reload_ms: i32,
    /// Optional explicit shot interval in milliseconds (defaults to `reload_ms`).
    #[serde(default)]
    pub fire_interval_ms: Option<i32>,
    /// Optional fire rate in rounds per minute (used if `fire_interval_ms` is omitted).
    #[serde(default)]
    pub rpm: Option<f32>,
    /// Direct hit and default peak splash damage.
    pub damage: i32,
    /// Explosive splash radius in Quake units.
    pub splash_radius: f32,
    /// Optional explicit peak splash damage (defaults to `damage` when `splash_radius > 0`).
    #[serde(default)]
    pub splash_damage: Option<i32>,
    /// Shell travel speed in Quake units/sec.
    pub projectile_speed: f32,
    /// Gravity multiplier (`0.0` = straight rocket, `1.0` = standard 800 u/s² arc).
    #[serde(default = "default_one")]
    pub gravity_scale: f32,
    /// Rounds fired per trigger pull (`1..=12`, default `1`).
    #[serde(default = "default_burst_count")]
    pub burst_count: u8,
    /// Delay between rounds within a burst in milliseconds (`15..=5000`).
    #[serde(default = "default_burst_interval_ms")]
    pub burst_interval_ms: i32,
    /// Magazine/salvo size before `reload_ms` triggers (`0` = single-shot cooldown).
    #[serde(default)]
    pub clip_size: u16,
    /// Random angular spread cone half-angle in degrees (`0.0..=30.0`).
    #[serde(default)]
    pub spread_deg: f32,
    /// Optional VFS `.wav` / `.ogg` fire sound override.
    #[serde(default)]
    pub fire_sound: Option<String>,
}

impl VehicleMainCannonDef {
    pub(super) fn has_extended_params(&self) -> bool {
        self.fire_mode != VehicleWeaponFireMode::Projectile
            || self.fire_interval_ms.is_some()
            || self.rpm.is_some()
            || (self.gravity_scale - 1.0).abs() > 1e-4
            || self.splash_damage.is_some()
            || self.burst_count > 1
            || self.clip_size > 0
            || self.spread_deg > 0.0
            || self.fire_sound.is_some()
    }
}

/// `[weapons.top_mg]` secondary mounted machine gun specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleTopMgDef {
    /// Optional reference to an existing W:ET weapon profile (e.g. `"mg42"`, `"browning"`).
    #[serde(default)]
    pub weapon_ref: Option<String>,
    /// Firing mode (`"hitscan"` or `"projectile"`; defaults to `"hitscan"`).
    #[serde(default = "default_fire_mode_hitscan")]
    pub fire_mode: VehicleWeaponFireMode,
    /// MG mount pivot offset relative to the main turret pivot (or hull origin if no turret).
    pub pivot_offset: [f32; 3],
    /// Optional glTF/MD3 muzzle tag name (defaults to `"tag_muzzle_top_mg"`).
    #[serde(default)]
    pub muzzle_tag: Option<String>,
    /// Fire interval between rounds in milliseconds.
    pub fire_interval_ms: i32,
    /// Optional fire rate in rounds per minute (overrides `fire_interval_ms` if provided).
    #[serde(default)]
    pub rpm: Option<f32>,
    /// Hitscan or direct-hit damage per round.
    pub damage: i32,
    /// Projectile muzzle speed in Quake units/sec (required when `fire_mode = "projectile"`).
    #[serde(default)]
    pub projectile_speed: f32,
    /// Gravity multiplier when `fire_mode = "projectile"` (`0.0` = linear, `1.0` = standard arc).
    #[serde(default = "default_one")]
    pub gravity_scale: f32,
    /// Optional explosive splash radius in Quake units (`0.0` = direct hit only).
    #[serde(default)]
    pub splash_radius: f32,
    /// Optional peak explosive splash damage (defaults to `damage` when `splash_radius > 0`).
    #[serde(default)]
    pub splash_damage: Option<i32>,
    /// Rounds fired per trigger pull (`1..=12`, default `1`).
    #[serde(default = "default_burst_count")]
    pub burst_count: u8,
    /// Delay between rounds within a burst in milliseconds (`15..=5000`).
    #[serde(default = "default_burst_interval_ms")]
    pub burst_interval_ms: i32,
    /// Optional magazine/clip size before `reload_ms` triggers (`0` = unlimited).
    #[serde(default)]
    pub clip_size: u16,
    /// Reload delay in milliseconds when `clip_size > 0` (`0` = disabled).
    #[serde(default)]
    pub reload_ms: i32,
    /// Random angular spread cone half-angle in degrees (`0.0..=30.0`).
    #[serde(default)]
    pub spread_deg: f32,
    /// Heat added per shot on the `0..=255` overheat scale.
    pub heat_per_shot: u8,
    /// Heat cooled per second.
    pub cool_per_sec: f32,
    /// Traverse slew rate in degrees/sec (defaults to `180.0`).
    #[serde(default = "default_top_mg_slew")]
    pub slew_deg_per_sec: f32,
    /// Optional VFS `.wav` / `.ogg` fire sound override.
    #[serde(default)]
    pub fire_sound: Option<String>,
}

impl VehicleTopMgDef {
    pub(super) fn has_extended_params(&self) -> bool {
        self.fire_mode != VehicleWeaponFireMode::Hitscan
            || self.rpm.is_some()
            || self.projectile_speed > 0.0
            || self.splash_radius > 0.0
            || self.splash_damage.is_some()
            || self.burst_count > 1
            || self.clip_size > 0
            || self.reload_ms > 0
            || self.spread_deg > 0.0
            || self.fire_sound.is_some()
    }
}

/// One `[[weapons.custom]]` data-driven mounted weapon bound by any seat's `weapon_slot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleCustomWeaponDef {
    /// Unique lowercase weapon slot identifier referenced by `[[seats]] weapon_slot`.
    pub slot: String,
    /// Optional reference to an existing W:ET weapon profile (metadata / icon fallback).
    #[serde(default)]
    pub weapon_ref: Option<String>,
    /// Firing mode (`"hitscan"` or `"projectile"`, default `"projectile"`).
    #[serde(default = "default_fire_mode_projectile")]
    pub fire_mode: VehicleWeaponFireMode,
    /// Weapon mount pivot offset in local hull (or turret) Z-up coordinates.
    #[serde(default)]
    pub pivot_offset: [f32; 3],
    /// Muzzle offset relative to [`Self::pivot_offset`] in the weapon's aim frame.
    #[serde(default)]
    pub muzzle_offset: [f32; 3],
    /// Optional glTF/MD3 muzzle tag name (e.g. `"tag_muzzle_rocket"`).
    #[serde(default)]
    pub muzzle_tag: Option<String>,
    /// Traverse slew rate in degrees/sec (`0.0` = coaxial / instant seat aim).
    #[serde(default = "default_top_mg_slew")]
    pub slew_deg_per_sec: f32,
    /// Direct hit damage per round or projectile (`1..=2000`).
    pub damage: i32,
    /// Fire interval between shots/bursts in milliseconds (derived from `rpm` if omitted).
    #[serde(default)]
    pub fire_interval_ms: Option<i32>,
    /// Alternative fire rate in rounds per minute (`fire_interval_ms` takes precedence if set).
    #[serde(default)]
    pub rpm: Option<f32>,
    /// Projectile muzzle velocity in Quake units/sec (required when `fire_mode = "projectile"`).
    #[serde(default)]
    pub projectile_speed: f32,
    /// Ballistic gravity multiplier (`0.0` = linear rocket, `1.0` = standard 800 u/s² arc).
    #[serde(default = "default_one")]
    pub gravity_scale: f32,
    /// Explosive splash radius in Quake units (`0.0` = direct hit only).
    #[serde(default)]
    pub splash_radius: f32,
    /// Peak explosive splash damage (defaults to `damage` when `splash_radius > 0`).
    #[serde(default)]
    pub splash_damage: Option<i32>,
    /// Rounds fired per trigger pull (`1..=12`, default `1`).
    #[serde(default = "default_burst_count")]
    pub burst_count: u8,
    /// Delay between rounds within a burst in milliseconds (`15..=5000`).
    #[serde(default = "default_burst_interval_ms")]
    pub burst_interval_ms: i32,
    /// Magazine/salvo size before `reload_ms` triggers (`0` = unlimited).
    #[serde(default)]
    pub clip_size: u16,
    /// Reload time in milliseconds when `clip_size > 0` (`50..=60000`).
    #[serde(default = "default_custom_reload_ms")]
    pub reload_ms: i32,
    /// Random angular spread cone half-angle in degrees (`0.0..=30.0`).
    #[serde(default)]
    pub spread_deg: f32,
    /// Optional heat added per shot (`0` = no overheat).
    #[serde(default)]
    pub heat_per_shot: u8,
    /// Heat cooled per second when `heat_per_shot > 0`.
    #[serde(default)]
    pub cool_per_sec: f32,
    /// Optional VFS `.wav` / `.ogg` fire sound override.
    #[serde(default)]
    pub fire_sound: Option<String>,
}

/// `[weapons]` optional mounted weapons table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleWeaponsDef {
    /// Primary turret/cannon weapon (operated by a `driver_gunner` seat).
    #[serde(default)]
    pub main_cannon: Option<VehicleMainCannonDef>,
    /// Secondary mounted MG (operated by a `gunner` seat).
    #[serde(default)]
    pub top_mg: Option<VehicleTopMgDef>,
    /// Additional custom data-driven weapon slots bound by `[[seats]] weapon_slot`.
    #[serde(default)]
    pub custom: Vec<VehicleCustomWeaponDef>,
}

/// `[render]` model paths, damaged variants, and articulation node names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleRenderDef {
    /// Primary LOD0 model VFS path (`.glb` or `.md3`).
    pub model_lod0: String,
    /// Optional distant / Low-tier LOD1 model VFS path (`.glb` or `.md3`).
    #[serde(default)]
    pub model_lod1: Option<String>,
    /// Optional destroyed/damaged wreck model VFS path (`.glb` or `.md3`).
    #[serde(default)]
    pub damaged_model: Option<String>,
    /// Optional stock Allies hull `.md3` override (used by built-in stock vehicles).
    #[serde(default)]
    pub stock_hull_allies: Option<String>,
    /// Optional stock Axis hull `.md3` override.
    #[serde(default)]
    pub stock_hull_axis: Option<String>,
    /// Optional stock Allies turret `.md3` override.
    #[serde(default)]
    pub stock_turret_allies: Option<String>,
    /// Optional stock Axis turret `.md3` override.
    #[serde(default)]
    pub stock_turret_axis: Option<String>,
    /// Optional stock Axis damaged wreck `.md3` override.
    #[serde(default)]
    pub stock_damaged_axis: Option<String>,
    /// Optional articulated stock W:ET rig (`"churchill"` or `"opel_blitz"`) rendered instead of
    /// the model paths, as the built-in `tank` / `transport_truck` do ([`Self::stock_rig_type`]).
    #[serde(default)]
    pub stock_rig: Option<String>,
    /// Root hull glTF node name (defaults to `"hull"`).
    #[serde(default)]
    pub hull_node: Option<String>,
    /// Main turret glTF node name (e.g. `"turret"`).
    #[serde(default)]
    pub turret_node: Option<String>,
    /// Main cannon barrel glTF node name (e.g. `"barrel"`).
    #[serde(default)]
    pub barrel_node: Option<String>,
    /// Top-mounted MG glTF node name (e.g. `"top_mg_mount"`).
    #[serde(default)]
    pub top_mg_node: Option<String>,
    /// Track/tread glTF node names (e.g. `["tread_left", "tread_right"]`).
    #[serde(default)]
    pub track_nodes: Vec<String>,
    /// Spinning wheel glTF node names (e.g. `["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]`).
    #[serde(default)]
    pub wheel_nodes: Vec<String>,
    /// Subset of wheel glTF node names that deflect with steering
    /// (e.g. `["wheel_fl", "wheel_fr"]`).
    #[serde(default)]
    pub steerable_wheel_nodes: Vec<String>,
}

impl VehicleRenderDef {
    /// Built-in articulated stock rig selected by [`Self::stock_rig`]: `"churchill"` ->
    /// [`VehicleType::Tank`], `"opel_blitz"` -> [`VehicleType::TransportTruck`].
    #[must_use]
    pub fn stock_rig_type(&self) -> Option<VehicleType> {
        match self.stock_rig.as_deref()?.trim() {
            rig if rig.eq_ignore_ascii_case("churchill") => Some(VehicleType::Tank),
            rig if rig.eq_ignore_ascii_case("opel_blitz") => Some(VehicleType::TransportTruck),
            _ => None,
        }
    }
}

/// `[audio]` engine synthesis profile and sound-layer VFS paths.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleAudioDef {
    /// Engine synthesis tuning profile (`"tank"`, `"truck"`, or `"generic"`).
    #[serde(default)]
    pub engine_profile: Option<VehicleAudioProfile>,
    /// Idle engine loop VFS path (`.wav` / `.ogg`).
    #[serde(default)]
    pub idle_loop: Option<String>,
    /// Moving engine loop VFS path.
    #[serde(default)]
    pub move_loop: Option<String>,
    /// Engine rev-up transition cue VFS path (accepts `rev_up` or `revup`).
    #[serde(default, alias = "revup")]
    pub rev_up: Option<String>,
    /// Engine rev-down transition cue VFS path (accepts `rev_down` or `revdown`).
    #[serde(default, alias = "revdown")]
    pub rev_down: Option<String>,
    /// Optional continuous track clatter or tyre roll loop VFS path.
    #[serde(default)]
    pub track_or_tyre_loop: Option<String>,
    /// Optional turret traverse start cue.
    #[serde(default)]
    pub turret_start: Option<String>,
    /// Optional turret traverse continuous loop (accepts `turret_spin` or `turret_loop`).
    #[serde(default, alias = "turret_loop")]
    pub turret_spin: Option<String>,
    /// Optional turret traverse stop cue.
    #[serde(default)]
    pub turret_stop: Option<String>,
    /// Optional generic mounted weapon firing sound fallback.
    #[serde(default)]
    pub weapon_fire: Option<String>,
    /// Optional main weapon firing sound.
    #[serde(default)]
    pub main_weapon_fire: Option<String>,
    /// Optional mounted MG firing sound.
    #[serde(default)]
    pub mg_fire: Option<String>,
    /// Optional mounted MG overheat sound.
    #[serde(default)]
    pub mg_overheat: Option<String>,
    /// Optional vehicle destruction explosion sound.
    #[serde(default)]
    pub destruction: Option<String>,
    /// Optional suspension landing impact sound.
    #[serde(default)]
    pub suspension_thump: Option<String>,
    /// Optional horn one-shot, sounded by `+attack` from a seat with no weapon (e.g. the
    /// truck driver) and by bot drivers calling passengers aboard.
    #[serde(default)]
    pub horn: Option<String>,
    /// Whether the engine model simulates multi-gear upshifts/downshifts.
    #[serde(default)]
    pub has_gears: Option<bool>,
}

impl VehicleAudioDef {
    /// Effective main-weapon firing sound override (`main_weapon_fire` then `weapon_fire`).
    #[must_use]
    pub fn effective_main_weapon_fire(&self) -> Option<&str> {
        self.main_weapon_fire
            .as_deref()
            .or(self.weapon_fire.as_deref())
    }

    /// Effective secondary/MG firing sound override (`mg_fire` then `weapon_fire`).
    #[must_use]
    pub fn effective_mg_fire(&self) -> Option<&str> {
        self.mg_fire.as_deref().or(self.weapon_fire.as_deref())
    }
}

/// `[effects]` optional `.etgfx` particle/visual effect hooks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleEffectsDef {
    /// Engine exhaust plume `.etgfx` path.
    #[serde(default)]
    pub exhaust: Option<String>,
    /// Low-health damage smoke `.etgfx` path.
    #[serde(default)]
    pub damaged_smoke: Option<String>,
    /// Critical-health fire `.etgfx` path.
    #[serde(default)]
    pub critical_fire: Option<String>,
    /// Vehicle destruction explosion/wreck `.etgfx` path.
    #[serde(default)]
    pub destruction: Option<String>,
    /// Main cannon muzzle blast `.etgfx` path.
    #[serde(default)]
    pub main_muzzle: Option<String>,
    /// Top MG muzzle flash `.etgfx` path.
    #[serde(default)]
    pub mg_muzzle: Option<String>,
}

/// Complete parsed and validated `vehicles/<name>.vehicle.toml` definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleDefinition {
    /// Schema version (must equal [`VEHICLE_DEF_SCHEMA_VERSION`]).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Unique lowercase vehicle identifier matching the filename stem
    /// (`vehicles/<name>.vehicle.toml`).
    pub name: String,
    /// Human-readable display name for HUD and kill feed.
    pub display_name: String,
    /// Drivetrain mobility class (`tracked` or `wheeled`).
    pub class: VehicleClass,
    /// Optional built-in archetype (`"tank"` / `"transport_truck"`) whose legacy behaviours
    /// (sprung-body tuning, damage and shell rules, fallback rig) this definition inherits; see
    /// [`DynamicVehicleSpec::legacy_vehicle_type`].
    #[serde(default)]
    pub archetype: Option<String>,
    /// Optional battlefield role (e.g. `"tank"`, `"transport_truck"`) that `vehicle_spawn` pads
    /// with a `vehicle_role` key resolve per owning team
    /// ([`super::VehicleDefRegistry::resolve_role`]).
    #[serde(default)]
    pub role: Option<String>,
    /// Faction this definition is the [`Self::role`] vehicle for (omitted = any team).
    #[serde(default)]
    pub team: Option<VehicleFaction>,
    /// Hull collision bounds, clearance, and mass.
    pub hull: VehicleHullDef,
    /// Speed, acceleration, braking, steering, and climb limits.
    pub handling: VehicleHandlingDef,
    /// Optional water-plane buoyancy & marine propulsion tuning (`watercraft` / `amphibious`).
    #[serde(default)]
    pub buoyancy: Option<VehicleBuoyancyDef>,
    /// Raycast suspension probes and chassis tilt dynamics.
    pub suspension: VehicleSuspensionDef,
    /// Hull durability, respawn delay, and damage multipliers.
    pub health: VehicleHealthDef,
    /// Ordered crew seats (`1..=MAX_VEHICLE_SEATS`; seat 0 must be a driver).
    pub seats: Vec<VehicleSeatDef>,
    /// Optional mounted weapons.
    #[serde(default)]
    pub weapons: VehicleWeaponsDef,
    /// Model paths and articulation node metadata.
    pub render: VehicleRenderDef,
    /// Engine audio profile and sound layer paths.
    #[serde(default)]
    pub audio: VehicleAudioDef,
    /// `.etgfx` effect hooks for exhaust, damage, and destruction.
    #[serde(default)]
    pub effects: VehicleEffectsDef,
}

impl VehicleDefinition {
    /// Parse and strictly validate an untrusted `vehicles/<name>.vehicle.toml` string.
    ///
    /// Enforces byte size caps, schema version, finite bounded numeric values, seat limits,
    /// weapon slot consistency, and sanitized relative VFS paths so untrusted PK3 data can never
    /// panic or OOM.
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] describing the first syntax or validation failure.
    pub fn parse_toml(input: &str) -> Result<Self, VehicleDefError> {
        if input.len() > MAX_VEHICLE_DEF_BYTES {
            return Err(VehicleDefError::TooLarge {
                bytes: input.len(),
                max: MAX_VEHICLE_DEF_BYTES,
            });
        }
        let mut def: Self =
            toml::from_str(input).map_err(|e| VehicleDefError::Parse(e.to_string()))?;
        def.name = normalize_vehicle_name(&def.name);
        def.display_name = def.display_name.trim().to_owned();
        def.validate()?;
        Ok(def)
    }

    /// Convert this validated definition into a runtime [`DynamicVehicleSpec`].
    #[must_use]
    pub fn to_vehicle_spec(&self) -> DynamicVehicleSpec {
        to_vehicle_spec(self)
    }

    /// Effective engine audio profile (explicit `[audio] engine_profile`, or inferred from
    /// [`Self::class`]).
    #[must_use]
    pub const fn effective_audio_profile(&self) -> VehicleAudioProfile {
        match self.audio.engine_profile {
            Some(profile) => profile,
            None => match self.class {
                VehicleClass::Tracked => VehicleAudioProfile::Tank,
                VehicleClass::Wheeled | VehicleClass::Amphibious => VehicleAudioProfile::Truck,
                VehicleClass::Watercraft => VehicleAudioProfile::Generic,
            },
        }
    }
}

fn default_schema_version() -> u32 {
    VEHICLE_DEF_SCHEMA_VERSION
}

pub(super) fn default_mass_kg() -> f32 {
    3_500.0
}

fn default_body_pitch_per_g() -> f32 {
    4.0
}

fn default_body_roll_per_g() -> f32 {
    3.0
}

fn default_one() -> f32 {
    1.0
}

fn default_respawn_ms() -> i32 {
    30_000
}

fn default_true() -> bool {
    true
}

fn default_top_mg_slew() -> f32 {
    DEFAULT_TOP_MG_SLEW_DEG_PER_SEC
}

fn default_fire_mode_projectile() -> VehicleWeaponFireMode {
    VehicleWeaponFireMode::Projectile
}

fn default_fire_mode_hitscan() -> VehicleWeaponFireMode {
    VehicleWeaponFireMode::Hitscan
}

fn default_burst_count() -> u8 {
    1
}

fn default_burst_interval_ms() -> i32 {
    DEFAULT_BURST_INTERVAL_MS
}

fn default_custom_reload_ms() -> i32 {
    DEFAULT_CUSTOM_RELOAD_MS
}

fn default_buoyancy_draft() -> f32 {
    DEFAULT_BUOYANCY_DRAFT
}

fn default_water_max_speed() -> f32 {
    DEFAULT_WATER_MAX_SPEED
}

fn default_water_accel() -> f32 {
    DEFAULT_WATER_ACCEL
}

fn default_water_turn_rate() -> f32 {
    DEFAULT_WATER_TURN_RATE
}

fn default_water_drag() -> f32 {
    DEFAULT_WATER_DRAG
}

fn default_buoyancy_stiffness() -> f32 {
    DEFAULT_BUOYANCY_STIFFNESS
}
