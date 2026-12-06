//! Water-buoyancy sampling and hydrodynamic propulsion for floating vehicles.

use glam::Vec3;

use super::super::VehicleMoveState;
use super::super::definition::VehicleBuoyancyDef;
use super::{ChassisSpecRef, HullFrame, MAX_PROBES};
use crate::collision_world::CollisionWorld;
use crate::contents::CONTENTS_WATER;

/// Binary search iterations used to locate the `CONTENTS_WATER` surface height above a probe.
const WATER_SURFACE_SEARCH_STEPS: usize = 10;

/// Vertical ceiling (Quake units above hull top) checked when locating a water surface.
const WATER_SURFACE_SEARCH_CEILING: f32 = 256.0;

/// Maximum upward buoyancy acceleration expressed as a multiple of `gravity`.
const MAX_BUOYANCY_G_MULT: f32 = 3.5;

/// Vertical damping ratio for water heave oscillations (`0.85` = heavily damped marine settling).
const WATER_HEAVE_DAMPING_RATIO: f32 = 0.85;

/// Baseline rudder/thrust steering authority at zero speed in water (`0..=1`).
pub(super) const WATER_MIN_STEER_AUTH: f32 = 0.35;

/// Result of one water-buoyancy probe pass for [`crate::vehicle::VehicleClass::Watercraft`] /
/// [`crate::vehicle::VehicleClass::Amphibious`] vehicles.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct WaterSample {
    /// Probes currently immersed in `CONTENTS_WATER`.
    pub(super) contacts: usize,
    /// Total probes evaluated.
    pub(super) probes: usize,
    /// Summed upward buoyancy + vertical water-damping acceleration along world `+Z` (units/s²).
    pub(super) accel: f32,
    /// Target horizontal `(pitch, roll)` in degrees when floating on water.
    pub(super) tilt: Option<(f32, f32)>,
}

impl WaterSample {
    pub(super) fn fraction(&self) -> f32 {
        if self.contacts == 0 || self.probes == 0 {
            0.0
        } else {
            self.contacts as f32 / self.probes as f32
        }
    }
}

/// Sample `CONTENTS_WATER` immersion at each suspension probe and compute deterministic upward
/// buoyancy + vertical damping acceleration for floating vehicles.
pub(super) fn sample_water_buoyancy(
    spec: &ChassisSpecRef<'_>,
    state: &VehicleMoveState,
    frame: &HullFrame,
    gravity: f32,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> WaterSample {
    let Some(buoy) = spec.buoyancy else {
        return WaterSample::default();
    };
    if !spec.class.can_float() {
        return WaterSample::default();
    }
    let probes = &spec.suspension_probes[..spec.suspension_probes.len().min(MAX_PROBES)];
    let mut sample = WaterSample {
        contacts: 0,
        probes: probes.len(),
        accel: 0.0,
        tilt: None,
    };
    if probes.is_empty() {
        return sample;
    }

    let n = probes.len() as f32;
    let draft = buoy.draft.max(1.0);
    let stiffness = buoy.buoyancy_stiffness.max(1.0);
    let vert_damping = 2.0 * WATER_HEAVE_DAMPING_RATIO * stiffness.sqrt();
    let search_top = state.origin.z + spec.hull_maxs.z + WATER_SURFACE_SEARCH_CEILING;

    for probe in probes {
        let keel =
            state.origin + frame.fwd * probe.x + frame.left * probe.y + frame.up * spec.hull_mins.z;
        let low_probe = Vec3::new(keel.x, keel.y, keel.z + 1.0);
        if (world.point_contents_world_and_entities(low_probe, pass_entity_num) & CONTENTS_WATER)
            == 0
        {
            continue;
        }
        let mut lo = low_probe.z;
        let mut hi = search_top.max(lo + draft + 16.0);
        let water_z = if (world
            .point_contents_world_and_entities(Vec3::new(keel.x, keel.y, hi), pass_entity_num)
            & CONTENTS_WATER)
            != 0
        {
            hi
        } else {
            for _ in 0..WATER_SURFACE_SEARCH_STEPS {
                let mid = 0.5 * (lo + hi);
                if (world.point_contents_world_and_entities(
                    Vec3::new(keel.x, keel.y, mid),
                    pass_entity_num,
                ) & CONTENTS_WATER)
                    != 0
                {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            lo
        };

        let immersion = (water_z - keel.z).max(0.0);
        let probe_accel = if immersion >= draft {
            let excess = immersion - draft;
            (gravity + stiffness * excess - vert_damping * state.velocity.z)
                .clamp(0.0, gravity * MAX_BUOYANCY_G_MULT)
        } else {
            let frac = (immersion / draft).clamp(0.0, 1.0);
            let deficit = draft - immersion;
            let spring = (gravity * frac - stiffness * deficit * 0.25).max(0.0);
            (spring - vert_damping * frac * state.velocity.z).max(0.0)
        };
        sample.accel += probe_accel / n;
        sample.contacts += 1;
    }

    if sample.contacts > 0 {
        sample.tilt = Some((0.0, 0.0));
    }
    sample
}

/// Hydrodynamic propulsion, reverse braking, and keel lateral drag in water.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_water_drive(
    buoy: VehicleBuoyancyDef,
    v_fwd: f32,
    v_left: f32,
    throttle: f32,
    handbrake: bool,
    driving: bool,
    water_frac: f32,
    dt: f32,
) -> (f32, f32) {
    let frac = water_frac.clamp(0.0, 1.0);
    if frac <= 0.0 {
        return (v_fwd, v_left);
    }
    let drag = buoy.water_drag.max(0.05) * frac;
    let max_fwd = buoy.water_max_speed.max(1.0);
    let max_rev = max_fwd * 0.45;
    let mut fwd = v_fwd;
    if handbrake || !driving {
        fwd *= (1.0 - drag * 2.5 * dt).max(0.0);
    } else if throttle.abs() > 0.01 {
        let reversing = (throttle > 0.0 && fwd < -4.0) || (throttle < 0.0 && fwd > 4.0);
        let thrust = if reversing {
            buoy.water_accel * 1.5
        } else {
            buoy.water_accel
        };
        fwd += throttle * thrust * frac * dt;
        // Apply light ambient water drag only when exceeding speed caps or coasting.
        let overspeed_step = buoy.water_accel * 1.5 * dt;
        if fwd > max_fwd {
            fwd = (fwd - overspeed_step).max(max_fwd);
        } else if fwd < -max_rev {
            fwd = (fwd + overspeed_step).min(-max_rev);
        }
    } else {
        fwd *= (1.0 - drag * dt).max(0.0);
    }
    let left = v_left * (1.0 - drag * 2.5 * dt).max(0.0);
    (fwd, left)
}
