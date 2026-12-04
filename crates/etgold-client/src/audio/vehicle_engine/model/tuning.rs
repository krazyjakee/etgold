//! Static engine tuning curves and frame-rate-independent smoothing helpers.

use etgold_physics::{
    DynamicVehicleSpec, TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleAudioProfile, VehicleDefinition,
};

use super::classify::VehicleAudioArchetype;

impl VehicleAudioArchetype {
    #[must_use]
    pub const fn tuning(self) -> EngineTuning {
        match self {
            Self::Tank => TANK_ENGINE_TUNING,
            Self::Truck => TRUCK_ENGINE_TUNING,
            Self::Generic => GENERIC_ENGINE_TUNING,
        }
    }
}

/// Static engine sound tuning curves for one [`VehicleAudioArchetype`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineTuning {
    /// Reference top speed (Quake units/sec) for Native drivable vehicles.
    pub native_ref_speed: f32,
    /// Baseline reference speed (Quake units/sec) for classic scripted `ET_MOVER` vehicles.
    pub classic_ref_speed: f32,
    /// Hull yaw rate (deg/sec) that produces full neutral-steer load (`0` = wheeled).
    pub pivot_yaw_ref_deg_per_sec: f32,
    pub rpm_rise_rate: f32,
    pub rpm_fall_rate: f32,
    pub load_rise_rate: f32,
    pub load_fall_rate: f32,
    pub drive_rise_rate: f32,
    pub drive_fall_rate: f32,
    pub idle_speed_min: f32,
    pub idle_speed_max: f32,
    pub move_speed_min: f32,
    pub move_speed_max: f32,
    pub cutoff_idle_hz: f32,
    pub cutoff_load_hz: f32,
    pub cabin_cutoff_hz: f32,
    pub base_gain: f32,
    pub has_gears: bool,
}

pub const TANK_ENGINE_TUNING: EngineTuning = EngineTuning {
    native_ref_speed: TANK_SPEC.max_forward_speed,
    classic_ref_speed: 95.0,
    pivot_yaw_ref_deg_per_sec: TANK_SPEC.turn_rate_deg_per_sec,
    rpm_rise_rate: 2.6,
    rpm_fall_rate: 1.8,
    load_rise_rate: 4.5,
    load_fall_rate: 2.8,
    drive_rise_rate: 3.2,
    drive_fall_rate: 2.2,
    idle_speed_min: 0.92,
    idle_speed_max: 1.16,
    move_speed_min: 0.78,
    move_speed_max: 1.28,
    cutoff_idle_hz: 4_500.0,
    cutoff_load_hz: 16_000.0,
    cabin_cutoff_hz: 4_800.0,
    base_gain: 0.96,
    has_gears: false,
};

pub const TRUCK_ENGINE_TUNING: EngineTuning = EngineTuning {
    native_ref_speed: TRANSPORT_TRUCK_SPEC.max_forward_speed,
    classic_ref_speed: 145.0,
    pivot_yaw_ref_deg_per_sec: 0.0,
    rpm_rise_rate: 4.2,
    rpm_fall_rate: 2.9,
    load_rise_rate: 5.5,
    load_fall_rate: 3.4,
    drive_rise_rate: 3.8,
    drive_fall_rate: 2.5,
    idle_speed_min: 0.94,
    idle_speed_max: 1.18,
    move_speed_min: 0.76,
    move_speed_max: 1.34,
    cutoff_idle_hz: 4_200.0,
    cutoff_load_hz: 16_500.0,
    cabin_cutoff_hz: 5_400.0,
    base_gain: 0.90,
    has_gears: true,
};

pub const GENERIC_ENGINE_TUNING: EngineTuning = EngineTuning {
    native_ref_speed: 160.0,
    classic_ref_speed: 110.0,
    pivot_yaw_ref_deg_per_sec: 45.0,
    rpm_rise_rate: 3.0,
    rpm_fall_rate: 2.2,
    load_rise_rate: 4.0,
    load_fall_rate: 2.6,
    drive_rise_rate: 3.0,
    drive_fall_rate: 2.2,
    idle_speed_min: 0.92,
    idle_speed_max: 1.14,
    move_speed_min: 0.84,
    move_speed_max: 1.24,
    cutoff_idle_hz: 2_200.0,
    cutoff_load_hz: 14_000.0,
    cabin_cutoff_hz: 4_200.0,
    base_gain: 0.85,
    has_gears: false,
};

impl EngineTuning {
    /// Derive engine synthesis tuning from any data-driven [`VehicleDefinition`] +
    /// [`DynamicVehicleSpec`]. Built-in `tank` and `transport_truck` match [`TANK_ENGINE_TUNING`]
    /// and [`TRUCK_ENGINE_TUNING`] exactly; custom definitions calibrate RPM/speed reference,
    /// tracked neutral-steer load, and simulated gearbox from their handling & `[audio]` fields.
    #[must_use]
    pub fn for_definition(def: &VehicleDefinition, spec: &DynamicVehicleSpec) -> Self {
        let profile = def.effective_audio_profile();
        let mut tuning = VehicleAudioArchetype::from_audio_profile(profile).tuning();
        if spec.max_forward_speed.is_finite() && spec.max_forward_speed > 0.0 {
            tuning.native_ref_speed = spec.max_forward_speed;
        }
        tuning.pivot_yaw_ref_deg_per_sec = if spec.tracked {
            spec.turn_rate_deg_per_sec.max(1.0)
        } else {
            0.0
        };
        tuning.has_gears = def.audio.has_gears.unwrap_or(match profile {
            VehicleAudioProfile::Truck => true,
            VehicleAudioProfile::Tank => false,
            VehicleAudioProfile::Generic => !spec.tracked,
        });
        tuning
    }
}

/// Exponential smoothing helper (`1 - exp(-rate * dt)`), frame-rate independent.
#[inline]
pub(super) fn exp_alpha(rate: f32, dt: f32) -> f32 {
    if dt <= 0.0 || rate <= 0.0 {
        0.0
    } else {
        1.0 - (-rate * dt).exp()
    }
}

/// Exponentially approaches `target` from `current` with separate rise and fall rates.
#[inline]
pub(super) fn smooth_asym(
    current: f32,
    target: f32,
    rise_rate: f32,
    fall_rate: f32,
    dt: f32,
) -> f32 {
    let rate = if target > current {
        rise_rate
    } else {
        fall_rate
    };
    current + (target - current) * exp_alpha(rate, dt)
}

#[inline]
pub(super) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub(super) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
