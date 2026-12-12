//! `script_mover` escort hull-offset and crush-zone avoidance solver.

use etgold_physics::{CollisionWorld, MASK_PLAYERSOLID};
use glam::{Vec2, Vec3};

use crate::bots::classic_modes::DEFAULT_VEHICLE_ESCORT_RADIUS;

/// Minimum lateral/longitudinal clearance (Quake units) kept outside a `script_mover` hull so an
/// escorting bot is never bumped or crushed by tracks/tires (18u player half-width + 16u margin).
pub const MOVER_CRUSH_MARGIN: f32 = 34.0;

/// Lookahead time (seconds) projected along a `script_mover`'s velocity vector to form its forward
/// crush corridor.
pub const MOVER_FORWARD_CRUSH_LEAD_SEC: f32 = 0.45;

/// Upper bound (Quake units) on the velocity-projected crush corridor ahead of a fast mover.
pub const MOVER_MAX_LEAD_DIST: f32 = 96.0;

/// Default half-extents (Quake units) used when a `script_mover` entity has not yet reported a
/// valid world AABB.
const DEFAULT_MOVER_HALF_EXTENTS: Vec3 = Vec3::new(96.0, 56.0, 48.0);

/// Kinematic and geometric snapshot of a live Classic `script_mover` (tank, truck, tug, train,
/// boat, or lift).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScriptMoverKinematics {
    /// Current world-space center/origin in Z-up Quake units.
    pub origin: Vec3,
    /// Instantaneous linear velocity in Z-up Quake units/sec.
    pub velocity: Vec3,
    /// Hull heading yaw in degrees (`0 = +X`, `90 = +Y`).
    pub yaw_deg: f32,
    /// Local-space hull minimum bounds relative to [`Self::origin`].
    pub hull_mins: Vec3,
    /// Local-space hull maximum bounds relative to [`Self::origin`].
    pub hull_maxs: Vec3,
    /// Objective escort trigger radius in Quake units (e.g. `220.0`).
    pub escort_radius: f32,
}

impl ScriptMoverKinematics {
    /// Build mover kinematics from an entity's world-space `(absmin, absmax)` bounds, falling back
    /// to standard tank/truck dimensions if the AABB is empty or non-finite.
    #[must_use]
    pub fn from_world_aabb(
        origin: Vec3,
        velocity: Vec3,
        yaw_deg: f32,
        absmin: Vec3,
        absmax: Vec3,
        escort_radius: f32,
    ) -> Self {
        let valid_aabb = absmin.is_finite()
            && absmax.is_finite()
            && absmin.x < absmax.x
            && absmin.y < absmax.y
            && absmin.z < absmax.z;
        let (hull_mins, hull_maxs) = if valid_aabb {
            let half = (absmax - absmin) * 0.5;
            let clamped = Vec3::new(
                half.x.clamp(24.0, 220.0),
                half.y.clamp(24.0, 160.0),
                half.z.clamp(20.0, 160.0),
            );
            (-clamped, clamped)
        } else {
            (-DEFAULT_MOVER_HALF_EXTENTS, DEFAULT_MOVER_HALF_EXTENTS)
        };
        let radius = if escort_radius.is_finite() && escort_radius > 64.0 {
            escort_radius
        } else {
            DEFAULT_VEHICLE_ESCORT_RADIUS
        };
        Self {
            origin: if origin.is_finite() {
                origin
            } else {
                Vec3::ZERO
            },
            velocity: if velocity.is_finite() {
                velocity
            } else {
                Vec3::ZERO
            },
            yaw_deg: if yaw_deg.is_finite() { yaw_deg } else { 0.0 },
            hull_mins,
            hull_maxs,
            escort_radius: radius,
        }
    }

    /// Return `(center_xy, fwd_xy, left_xy, half_x, half_y, z_min, z_max)` in world Z-up space.
    #[must_use]
    fn hull_frame(&self) -> (Vec2, Vec2, Vec2, f32, f32, f32, f32) {
        let lo = self.hull_mins.min(self.hull_maxs);
        let hi = self.hull_mins.max(self.hull_maxs);
        let vel_xy = self.velocity.truncate();
        let fwd = if self.yaw_deg.is_finite() && (self.yaw_deg != 0.0 || vel_xy.length() < 8.0) {
            let (sin, cos) = self.yaw_deg.to_radians().sin_cos();
            Vec2::new(cos, sin)
        } else if vel_xy.length_squared() > 1e-4 {
            vel_xy.normalize()
        } else {
            Vec2::X
        };
        let left = fwd.perp();
        let local_center = (lo + hi) * 0.5;
        let center_xy = self.origin.truncate() + fwd * local_center.x + left * local_center.y;
        let half_x = ((hi.x - lo.x) * 0.5).max(20.0);
        let half_y = ((hi.y - lo.y) * 0.5).max(20.0);
        let z_min = self.origin.z + lo.z;
        let z_max = self.origin.z + hi.z;
        (center_xy, fwd, left, half_x, half_y, z_min, z_max)
    }

    /// Longitudinal travel speed projected onto the hull's forward axis (`> 0` forward, `< 0`
    /// reversing).
    #[inline]
    #[must_use]
    pub fn forward_speed(&self) -> f32 {
        let (_, fwd, _, _, _, _, _) = self.hull_frame();
        self.velocity.truncate().dot(fwd)
    }
}

/// Returns `true` when `pos` lies inside a `script_mover`'s hull footprint or velocity-projected
/// track crush zone.
#[must_use]
pub fn is_point_in_mover_crush_zone(pos: Vec3, mover: &ScriptMoverKinematics) -> bool {
    if !pos.is_finite() || !mover.origin.is_finite() {
        return false;
    }
    let (center_xy, fwd, left, half_x, half_y, z_min, z_max) = mover.hull_frame();
    if pos.z < z_min - 40.0 || pos.z > z_max + 24.0 {
        return false;
    }
    let rel = pos.truncate() - center_xy;
    let lx = rel.dot(fwd);
    let ly = rel.dot(left);

    let fwd_vel = mover.velocity.truncate().dot(fwd);
    let lead = (fwd_vel.abs() * MOVER_FORWARD_CRUSH_LEAD_SEC).min(MOVER_MAX_LEAD_DIST);

    let (back_ext, front_ext) = if fwd_vel > 12.0 {
        (
            half_x + MOVER_CRUSH_MARGIN,
            half_x + MOVER_CRUSH_MARGIN + lead,
        )
    } else if fwd_vel < -12.0 {
        (
            half_x + MOVER_CRUSH_MARGIN + lead,
            half_x + MOVER_CRUSH_MARGIN,
        )
    } else {
        // Stationary mover: keep a modest nose buffer so escorts never camp dead-center ahead
        // of the bumper right before the vehicle resumes moving.
        (
            half_x + MOVER_CRUSH_MARGIN,
            half_x + MOVER_CRUSH_MARGIN + 18.0,
        )
    };

    lx > -back_ext && lx < front_ext && ly.abs() < half_y + MOVER_CRUSH_MARGIN
}

/// Output of [`solve_script_mover_escort_pos`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EscortSlotPlan {
    /// World-space Z-up destination keeping the bot inside escort radius and clear of the tracks.
    pub target_pos: Vec3,
    /// `true` when `bot_origin` is currently within `mover.escort_radius`.
    pub in_escort_radius: bool,
    /// `true` when `bot_origin` is inside the crush zone and must urgently evade laterally/rear.
    pub urgent_evade: bool,
}

/// Compute a dynamic hull-offset escort position around a moving `script_mover` (tank, truck, or
/// tug) that keeps the bot inside `mover.escort_radius` while staying clear of the hull and track
/// crush corridor.
///
/// Multiple bots with distinct `slot_index` values fan out across rear-left, rear-right, rear, and
/// flank offsets instead of stacking on a single point. When `world` is provided, candidates are
/// checked against `MASK_PLAYERSOLID` geometry so bots avoid walls and drop-offs.
#[must_use]
pub fn solve_script_mover_escort_pos(
    bot_origin: Vec3,
    slot_index: usize,
    mover: &ScriptMoverKinematics,
    world: Option<&dyn CollisionWorld>,
) -> EscortSlotPlan {
    let in_crush = is_point_in_mover_crush_zone(bot_origin, mover);
    let in_escort_radius =
        bot_origin.is_finite() && bot_origin.distance(mover.origin) <= mover.escort_radius;

    let (center_xy, fwd, left, half_x, half_y, _, _) = mover.hull_frame();
    let fwd_vel = mover.velocity.truncate().dot(fwd);
    let reversing = fwd_vel < -12.0;

    let safe_x = half_x + MOVER_CRUSH_MARGIN + 14.0;
    let safe_y = half_y + MOVER_CRUSH_MARGIN + 14.0;
    let max_r = (mover.escort_radius - 16.0).max(safe_y + 8.0);

    // Clamp a local `(lx, ly)` offset so it stays strictly inside `max_r` while preserving at least
    // one axis outside the hull crush envelope.
    let clamp_to_escort_ring = |lx: f32, ly: f32| -> Vec2 {
        let v = Vec2::new(lx, ly);
        let len = v.length();
        if len > max_r && len > 1e-3 {
            let scaled = v * (max_r / len);
            if scaled.x.abs() < half_x + MOVER_CRUSH_MARGIN
                && scaled.y.abs() < half_y + MOVER_CRUSH_MARGIN
            {
                let y_sign = if ly >= 0.0 { 1.0 } else { -1.0 };
                let clamped_y = safe_y.min(max_r);
                let rem_x = (max_r * max_r - clamped_y * clamped_y).max(0.0).sqrt();
                Vec2::new(lx.clamp(-rem_x, rem_x), y_sign * clamped_y)
            } else {
                scaled
            }
        } else {
            v
        }
    };

    // Prefer rear & flanks when moving forward/stationary; shift to front/flanks when reversing.
    let trail_sign = if reversing { 1.0 } else { -1.0 };
    let base_candidates: [Vec2; 5] = [
        clamp_to_escort_ring(trail_sign * safe_x * 0.92, safe_y * 0.85),
        clamp_to_escort_ring(trail_sign * safe_x * 0.92, -safe_y * 0.85),
        clamp_to_escort_ring(trail_sign * safe_x, 0.0),
        clamp_to_escort_ring(trail_sign * half_x * 0.35, safe_y),
        clamp_to_escort_ring(trail_sign * half_x * 0.35, -safe_y),
    ];

    let probe_z = if bot_origin.is_finite() {
        bot_origin
            .z
            .clamp(mover.origin.z - 64.0, mover.origin.z + 64.0)
    } else {
        mover.origin.z
    };

    let mut best_pos: Option<Vec3> = None;
    let mut best_score = f32::INFINITY;

    for i in 0..base_candidates.len() {
        let idx = (slot_index + i) % base_candidates.len();
        let local = base_candidates[idx];
        let world_xy = center_xy + fwd * local.x + left * local.y;
        let cand = Vec3::new(world_xy.x, world_xy.y, probe_z);

        if is_point_in_mover_crush_zone(cand, mover) {
            continue;
        }
        if let Some(col_world) = world
            && !escort_point_clear(col_world, cand)
        {
            continue;
        }

        let dist = if bot_origin.is_finite() {
            bot_origin.truncate().distance(world_xy)
        } else {
            0.0
        };
        let slot_penalty = if in_crush { 0.0 } else { (i as f32) * 120.0 };
        let score = dist + slot_penalty;
        if score < best_score {
            best_score = score;
            best_pos = Some(cand);
        }
    }

    let target_pos = best_pos.unwrap_or_else(|| {
        let side = if bot_origin.is_finite() && (bot_origin.truncate() - center_xy).dot(left) < 0.0
        {
            -1.0
        } else {
            1.0
        };
        let fallback_xy = center_xy + left * (side * safe_y);
        Vec3::new(fallback_xy.x, fallback_xy.y, probe_z)
    });

    EscortSlotPlan {
        target_pos,
        in_escort_radius,
        urgent_evade: in_crush,
    }
}

/// Quick hull & ground clearance check for an escort candidate point against static world geometry.
fn escort_point_clear(world: &dyn CollisionWorld, pos: Vec3) -> bool {
    let mins = Vec3::new(-16.0, -16.0, -24.0 + 18.0);
    let maxs = Vec3::new(16.0, 16.0, 40.0);
    let tr = world.box_trace(pos, pos, mins, maxs, 0, MASK_PLAYERSOLID);
    if tr.start_solid || tr.all_solid {
        return false;
    }
    let down = world.box_trace(
        pos + Vec3::new(0.0, 0.0, 16.0),
        pos - Vec3::new(0.0, 0.0, 96.0),
        Vec3::new(-16.0, -16.0, -24.0),
        Vec3::new(16.0, 16.0, 40.0),
        0,
        MASK_PLAYERSOLID,
    );
    !down.start_solid && down.fraction < 1.0
}
