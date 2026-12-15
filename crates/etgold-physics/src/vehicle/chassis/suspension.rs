//! Raycast wheel/road-wheel suspension probing and contact-plane fitting.

use glam::Vec3;

use super::super::VehicleMoveState;
use super::{ChassisSpecRef, HullFrame, MAX_PROBES, MAX_TILT_DEG};
use crate::collision_world::CollisionWorld;
use crate::contents::{CONTENTS_PLAYERCLIP, MASK_SOLID};

/// Probes start this far above the chassis clearance (above any obstacle the chassis lets by).
const PROBE_MOUNT_ABOVE_CLEARANCE: f32 = 8.0;

/// Content mask for suspension probes: world geometry and other hulls, never player bodies.
const PROBE_MASK: u32 = MASK_SOLID | CONTENTS_PLAYERCLIP;

/// Upward correction per step when a probe's mount point starts inside solid geometry.
const EMBEDDED_PROBE_LIFT: f32 = 4.0;

/// Result of one suspension probe pass.
#[derive(Debug, Clone, Copy)]
pub(super) struct SuspensionSample {
    /// Probes whose wheel is within suspension range of the ground.
    pub(super) contacts: usize,
    /// Probes evaluated.
    pub(super) probes: usize,
    /// Summed spring + damper acceleration along the hull up axis (units/s²).
    pub(super) accel: f32,
    /// Bump-stop / un-embed correction to apply along world `+Z` (units).
    pub(super) lift: f32,
    /// Target `(pitch, roll)` in degrees from the wheel-contact plane (when any contact).
    pub(super) tilt: Option<(f32, f32)>,
    /// Mean contact surface normal (`+Z` when airborne).
    pub(super) ground_normal: Vec3,
}

impl SuspensionSample {
    pub(super) fn traction(&self) -> f32 {
        if self.contacts == 0 || self.probes == 0 {
            0.0
        } else {
            (self.contacts as f32 / self.probes as f32).sqrt()
        }
    }
}

/// Cast every suspension probe and accumulate spring forces, bump-stop lift and contact plane.
pub(super) fn sample_suspension(
    spec: &ChassisSpecRef<'_>,
    state: &VehicleMoveState,
    frame: &HullFrame,
    yaw_frame: &HullFrame,
    gravity: f32,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> SuspensionSample {
    let probes = &spec.suspension_probes[..spec.suspension_probes.len().min(MAX_PROBES)];
    let mut sample = SuspensionSample {
        contacts: 0,
        probes: probes.len(),
        accel: 0.0,
        lift: 0.0,
        tilt: None,
        ground_normal: Vec3::Z,
    };
    if probes.is_empty() {
        return sample;
    }

    let sag = spec.suspension_sag.max(1.0);
    let travel = spec.suspension_travel.max(0.0);
    let droop = spec.suspension_droop.max(0.0);
    let mount_z = spec.ground_clearance.max(travel) + PROBE_MOUNT_ABOVE_CLEARANCE;
    let ray_len = mount_z + droop;
    let n = probes.len() as f32;
    // Per-probe stiffness so the whole vehicle rests at `sag`, and per-probe damping giving the
    // configured heave damping ratio.
    let stiffness = gravity / (n * sag);
    let omega = (gravity / sag).sqrt();
    let damping = 2.0 * spec.suspension_damping.max(0.0) * omega / n;
    let max_compression = sag + travel;
    let heave_speed = state.velocity.dot(frame.up);

    let mut points = [Vec3::ZERO; MAX_PROBES];
    let mut normal_sum = Vec3::ZERO;
    for (slot, probe) in points.iter_mut().zip(probes) {
        let mount = state.origin + frame.fwd * probe.x + frame.left * probe.y + frame.up * mount_z;
        let end = mount - frame.up * ray_len;
        let tr = world.trace_world_and_entities(
            mount,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            pass_entity_num,
            PROBE_MASK,
            false,
        );
        let contact_point = if tr.start_solid || tr.all_solid {
            // Only a reachable top can support the suspension. An embedded probe
            // against a tall wall must not lift the vehicle another step every tick.
            let top = world.trace_world_and_entities(
                mount + Vec3::Z * spec.step_height,
                mount,
                Vec3::ZERO,
                Vec3::ZERO,
                pass_entity_num,
                PROBE_MASK,
                false,
            );
            if !top.start_solid
                && !top.all_solid
                && top.fraction < 1.0
                && top.plane_normal.z >= super::collision::WALL_NORMAL_Z
            {
                sample.lift = sample.lift.max(EMBEDDED_PROBE_LIFT);
                sample.contacts += 1;
                sample.accel += (stiffness * max_compression - damping * heave_speed).max(0.0);
                normal_sum += top.plane_normal;
                mount
            } else {
                end
            }
        } else if tr.fraction < 1.0 {
            let wheel_z = mount_z - tr.fraction * ray_len;
            let mut compression = sag + wheel_z;
            if compression > max_compression {
                sample.lift = sample.lift.max(compression - max_compression);
                compression = max_compression;
            }
            sample.contacts += 1;
            sample.accel += (stiffness * compression.max(0.0) - damping * heave_speed).max(0.0);
            normal_sum += tr.plane_normal;
            tr.end_pos
        } else {
            // Hanging wheel at full droop (lets an unsupported end sag under gravity).
            end
        };
        let rel = contact_point - state.origin;
        *slot = Vec3::new(rel.dot(yaw_frame.fwd), rel.dot(yaw_frame.left), rel.z);
    }

    if sample.contacts > 0 {
        sample.ground_normal = normal_sum.normalize_or(Vec3::Z);
        sample.tilt = fit_contact_plane(&points[..probes.len()]);
    }
    sample
}

/// Least-squares plane `z = a + b·x + c·y` through contact points given in the yaw-aligned
/// horizontal frame; returns the hull `(pitch, roll)` in degrees that lies flat on it.
fn fit_contact_plane(points: &[Vec3]) -> Option<(f32, f32)> {
    if points.len() < 3 {
        return None;
    }
    let inv_n = 1.0 / points.len() as f32;
    let mean = points.iter().fold(Vec3::ZERO, |acc, p| acc + *p) * inv_n;
    let (mut sxx, mut sxy, mut syy, mut sxz, mut syz) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for p in points {
        let d = *p - mean;
        sxx += d.x * d.x;
        sxy += d.x * d.y;
        syy += d.y * d.y;
        sxz += d.x * d.z;
        syz += d.y * d.z;
    }
    let det = sxx * syy - sxy * sxy;
    if !det.is_finite() || det <= 1e-3 {
        return None;
    }
    let slope_fwd = (sxz * syy - syz * sxy) / det;
    let slope_left = (syz * sxx - sxz * sxy) / det;
    if !(slope_fwd.is_finite() && slope_left.is_finite()) {
        return None;
    }
    // id Tech 3 pitch is positive nose-down; roll is positive right-side-down.
    Some((
        (-slope_fwd.atan().to_degrees()).clamp(-MAX_TILT_DEG, MAX_TILT_DEG),
        slope_left
            .atan()
            .to_degrees()
            .clamp(-MAX_TILT_DEG, MAX_TILT_DEG),
    ))
}
