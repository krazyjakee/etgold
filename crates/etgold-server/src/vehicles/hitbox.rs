//! Player hit volumes, hit regions and infantry antilag for Native hitscan.
//!
//! Ports the ET:Legacy `G_Trace` hit model without server-side MDX: each client is its body box
//! (`±18`, `-24..ClientHitboxMaxZ`) plus the head box of `G_BuildHead` and, when prone or dead,
//! the leg box of `G_BuildLeg` (both the non-`tag_head` fallback math). `IsHeadShot` /
//! `IsLegShot` re-trace 64 u from the impact point; `IsArmShot` tests the horizontal angle.
//! [`PlayerAntilag`] keeps the `clientMarkers` ring of `g_antilag.c`.

use std::collections::VecDeque;

use etgold_physics::bg_classes::{WP_MOBILE_BROWNING, WP_MOBILE_MG42};
use etgold_physics::{ENTITYNUM_NONE, EntityFlags, PmFlags, PmovePlayerState, angle_vectors};
use glam::Vec3;

use super::ordnance::means_of_death as mods;

/// `EV_MISSILE_HIT` (knife stab on a client: `otherEntityNum` = victim, `eventParm` = normal).
pub(in crate::vehicles) const EV_MISSILE_HIT: i32 = 58;
/// `EV_BULLET` (`otherEntityNum` = shooter, `otherEntityNum2` = hit entity, `modelindex` =
/// `hitEvent_t`, `weapon` = `modTable.weaponIcon`).
pub(in crate::vehicles) const EV_BULLET: i32 = 61;
/// `EV_LOSE_HAT` on the victim's first head shot (`eventParm` = `DirToByte(dir)`).
pub(in crate::vehicles) const EV_LOSE_HAT: i32 = 62;
/// `EV_PLAYER_HIT` on the attacker for non-bullet damage (`eventParm` = `hitEvent_t`).
pub(in crate::vehicles) const EV_PLAYER_HIT: i32 = 132;

/// `hitEvent_t`: no hit sound.
pub(in crate::vehicles) const HIT_NONE: i32 = 0;
/// `hitEvent_t`: head shot.
pub(in crate::vehicles) const HIT_HEADSHOT: i32 = 2;
/// `hitEvent_t`: body shot.
pub(in crate::vehicles) const HIT_BODYSHOT: i32 = 3;

/// `DEFAULT_BODYHEIGHT`.
const DEFAULT_BODYHEIGHT: f32 = 48.0;
/// `CROUCH_IDLE_BODYHEIGHT` (floor of the crouched hitbox under the head).
const CROUCH_IDLE_BODYHEIGHT: f32 = 21.0;
/// `DEAD_BODYHEIGHT`.
const DEAD_BODYHEIGHT: f32 = 4.0;
/// `PRONE_BODYHEIGHT` (floor of the prone hitbox under the head).
const PRONE_BODYHEIGHT: f32 = -8.0;
/// Player `r.mins` (all stances).
const BODY_MINS: Vec3 = Vec3::new(-18.0, -18.0, -24.0);
/// Player `r.maxs` x / y half-extent.
const BODY_HALF_WIDTH: f32 = 18.0;
/// `G_BuildHead` box (non-MDX).
const HEAD_MINS: Vec3 = Vec3::new(-6.0, -6.0, -2.0);
const HEAD_MAXS: Vec3 = Vec3::new(6.0, 6.0, 10.0);
/// `playerlegsProneMins` / `playerlegsProneMaxs`.
const LEGS_PRONE_MINS: Vec3 = Vec3::new(-13.5, -13.5, -24.0);
const LEGS_PRONE_MAXS: Vec3 = Vec3::new(13.5, 13.5, -14.4);
/// `IsHeadShot` / `IsLegShot` follow-up trace length.
const BODY_PART_TRACE: f32 = 64.0;
/// `MAX_CLIENT_MARKERS`.
pub(in crate::vehicles) const MAX_PLAYER_ANTILAG_SAMPLES: usize = 40;

/// `modTable[mod].isHeadshot`: the MODs whose hits can be head / leg / arm shots. The knife,
/// the mobile MG42 / Browning and the emplaced `MOD_MACHINEGUN` are not.
pub(in crate::vehicles) const fn mod_is_headshot(mod_id: i32) -> bool {
    matches!(
        mod_id,
        mods::MOD_LUGER
            | mods::MOD_COLT
            | mods::MOD_MP40
            | mods::MOD_THOMPSON
            | mods::MOD_STEN
            | mods::MOD_GARAND
            | mods::MOD_SILENCER
            | mods::MOD_FG42
            | mods::MOD_FG42SCOPE
            | mods::MOD_CARBINE
            | mods::MOD_KAR98
            | mods::MOD_SILENCED_COLT
            | mods::MOD_GARAND_SCOPE
            | mods::MOD_K43
            | mods::MOD_K43_SCOPE
            | mods::MOD_AKIMBO_COLT
            | mods::MOD_AKIMBO_LUGER
            | mods::MOD_AKIMBO_SILENCEDCOLT
            | mods::MOD_AKIMBO_SILENCEDLUGER
            | mods::MOD_MP34
    )
}

/// `modTable[mod].weaponIcon` for hitscan MODs; every other bullet MOD's icon is the firing
/// weapon itself (`fallback`).
pub(in crate::vehicles) const fn mod_weapon_icon(mod_id: i32, fallback: i32) -> i32 {
    match mod_id {
        mods::MOD_MACHINEGUN | mods::MOD_MOBILE_MG42 => WP_MOBILE_MG42,
        mods::MOD_MOBILE_BROWNING => WP_MOBILE_BROWNING,
        _ => fallback,
    }
}

/// `MOD_KNIFE` / `MOD_KNIFE_KABAR` (`Weapon_Knife` feedback instead of `EV_BULLET`).
pub(in crate::vehicles) const fn mod_is_melee(mod_id: i32) -> bool {
    matches!(mod_id, mods::MOD_KNIFE | mods::MOD_KNIFE_KABAR)
}

/// `SnapVectorTowards`: round each axis toward `to` so the impact stays on the near side.
pub(in crate::vehicles) fn snap_vector_towards(v: Vec3, to: Vec3) -> Vec3 {
    let snap = |a: f32, b: f32| if b <= a { a.floor() } else { a.ceil() };
    Vec3::new(snap(v.x, to.x), snap(v.y, to.y), snap(v.z, to.z))
}

/// Slab test of `start + dir * t` against a box: the entry distance in `[0, max_dist]` and the
/// entry face normal (`-dir` when `start` is already inside).
fn ray_box(start: Vec3, dir: Vec3, mins: Vec3, maxs: Vec3, max_dist: f32) -> Option<(f32, Vec3)> {
    let mut t_enter = 0.0_f32;
    let mut t_exit = max_dist;
    let mut normal = -dir;
    for axis in 0..3 {
        let (o, d) = (start[axis], dir[axis]);
        if d.abs() < 1e-6 {
            if o < mins[axis] || o > maxs[axis] {
                return None;
            }
            continue;
        }
        let inv = 1.0 / d;
        let (mut t1, mut t2) = ((mins[axis] - o) * inv, (maxs[axis] - o) * inv);
        // Entering through the min face faces -axis; through the max face (d < 0) +axis.
        let mut sign = -1.0;
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
            sign = 1.0;
        }
        if t1 > t_enter {
            t_enter = t1;
            normal = Vec3::AXES[axis] * sign;
        }
        t_exit = t_exit.min(t2);
        if t_enter > t_exit {
            return None;
        }
    }
    Some((t_enter, normal))
}

/// `LerpAngle`.
fn lerp_angle(from: f32, to: f32, frac: f32) -> f32 {
    let mut to = to;
    if to - from > 180.0 {
        to -= 360.0;
    }
    if to - from < -180.0 {
        to += 360.0;
    }
    from + frac * (to - from)
}

/// Player state that shapes the hit volume (one `clientMarker_t`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct HitPose {
    pub time_ms: i32,
    pub origin: Vec3,
    pub view_angles: Vec3,
    pub view_height: f32,
    pub crouch_view_height: f32,
    pub eflags: EntityFlags,
    pub pm_flags: PmFlags,
    pub on_ground: bool,
    pub prone_legs_offset: f32,
}

/// Result of a ray against one player's hit volume.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct PlayerTrace {
    /// Distance from the ray start to the impact on the body, head or leg box.
    pub distance: f32,
    /// Entry face normal of the box that was hit.
    pub normal: Vec3,
    /// `IsHeadShot` geometry: the 64 u follow-up trace from the impact reaches the head box.
    pub head: bool,
    /// `IsLegShot` geometry: the follow-up trace reaches the prone / dead leg box, or (standing /
    /// crouched) the impact is in the lowest 40% of the body box.
    pub legs: bool,
    /// `IsArmShot` geometry: hit from the side (view-relative).
    pub arms: bool,
}

impl HitPose {
    pub(in crate::vehicles) fn of(ps: &PmovePlayerState, time_ms: i32) -> Self {
        Self {
            time_ms,
            origin: ps.origin,
            view_angles: ps.view_angles,
            view_height: ps.view_height as f32,
            crouch_view_height: ps.crouch_view_height,
            eflags: ps.eflags,
            pm_flags: ps.pm_flags,
            on_ground: ps.ground_entity_num != ENTITYNUM_NONE,
            prone_legs_offset: ps.ext.prone_legs_offset,
        }
    }

    fn prone(&self) -> bool {
        self.eflags.contains(EntityFlags::PRONE)
    }

    fn dead(&self) -> bool {
        self.eflags.contains(EntityFlags::DEAD)
    }

    /// `G_BuildHead` without `tag_head`: the head box origin.
    pub(in crate::vehicles) fn head_origin(&self) -> Vec3 {
        let (prone, dead) = (self.prone(), self.dead());
        let height = if prone {
            self.view_height - 60.0
        } else if dead {
            self.view_height - 64.0
        } else if self.pm_flags.contains(PmFlags::DUCKED) {
            self.crouch_view_height - 12.0
        } else {
            self.view_height
        };
        let mut angles = self.view_angles;
        angles.x = if angles.x > 180.0 {
            (-360.0 + angles.x) * 0.75
        } else {
            angles.x * 0.75
        };
        if prone {
            angles.x = -10.0;
        }
        let (forward, right, up) = angle_vectors(angles);
        let mut v = if prone {
            forward * 24.0
        } else if dead {
            forward * -26.0 + right * 5.0
        } else {
            forward * 5.0 + right * 5.0
        };
        v += up * 18.0;
        let mut head = self.origin + v;
        head.z += height / 2.0;
        head
    }

    /// `G_BuildLeg` without MDX: the leg box origin when prone (behind) or dead (ahead).
    pub(in crate::vehicles) fn leg_origin(&self) -> Option<Vec3> {
        let (prone, dead) = (self.prone(), self.dead());
        if !prone && !dead {
            return None;
        }
        let (forward, _, _) = angle_vectors(self.view_angles);
        let flat = Vec3::new(forward.x, forward.y, 0.0).normalize_or_zero();
        let reach = if prone { -32.0 } else { 32.0 };
        Some(Vec3::new(
            self.origin.x + flat.x * reach,
            self.origin.y + flat.y * reach,
            self.origin.z + self.prone_legs_offset,
        ))
    }

    /// `ClientHitboxMaxZ` with the `G_BuildHead` head attached (as during `G_Trace`). Swimming
    /// players (anim movetype) use the standing height.
    pub(in crate::vehicles) fn body_max_z(&self, head: Vec3) -> f32 {
        let under_head = head.z - self.origin.z + HEAD_MINS.z;
        if self.dead() {
            DEAD_BODYHEIGHT
        } else if self.prone() {
            under_head.max(PRONE_BODYHEIGHT)
        } else if self.eflags.contains(EntityFlags::CROUCHING) && self.on_ground {
            under_head.max(CROUCH_IDLE_BODYHEIGHT)
        } else {
            DEFAULT_BODYHEIGHT
        }
    }

    /// `IsArmShot` geometry for an impact at `point`.
    fn arm_shot(&self, point: Vec3) -> bool {
        let path = Vec3::new(self.origin.x - point.x, self.origin.y - point.y, 0.0);
        let path = path.normalize_or_zero();
        let (forward, _, _) = angle_vectors(self.view_angles);
        let dot = path.x * forward.x + path.y * forward.y;
        // Not when facing the shot (`dot > 0.4`) or hit from behind (`dot < -0.75`).
        (-0.75..=0.4).contains(&dot)
    }

    /// Trace `start + dir * t` (`t <= max_dist`) against the body, head and leg boxes.
    pub(in crate::vehicles) fn trace(
        &self,
        start: Vec3,
        dir: Vec3,
        max_dist: f32,
    ) -> Option<PlayerTrace> {
        if !start.is_finite() || !dir.is_finite() || !self.origin.is_finite() || max_dist <= 0.0 {
            return None;
        }
        let head = self.head_origin();
        let head_box = (head + HEAD_MINS, head + HEAD_MAXS);
        let body_max = Vec3::new(BODY_HALF_WIDTH, BODY_HALF_WIDTH, self.body_max_z(head));
        let body_box = (self.origin + BODY_MINS, self.origin + body_max);
        let leg_box = self
            .leg_origin()
            .map(|c| (c + LEGS_PRONE_MINS, c + LEGS_PRONE_MAXS));

        let mut best: Option<(f32, Vec3)> = None;
        for (mins, maxs) in [Some(body_box), Some(head_box), leg_box]
            .into_iter()
            .flatten()
        {
            if let Some((t, n)) = ray_box(start, dir, mins, maxs, max_dist)
                && best.is_none_or(|(bt, _)| t < bt)
            {
                best = Some((t, n));
            }
        }
        let (distance, normal) = best?;
        let point = start + dir * distance;
        // `POSITION_READJUST` pulls a body-part impact back 1 u; probe from just before it.
        let probe = start + dir * (distance - 1.0).max(0.0);
        let reaches = |(mins, maxs): (Vec3, Vec3)| {
            ray_box(probe, dir, mins, maxs, BODY_PART_TRACE + 1.0).is_some()
        };
        let head_hit = reaches(head_box);
        let legs = match leg_box {
            Some(b) => reaches(b),
            None => {
                let height = point.z - body_box.0.z;
                height < (body_box.1.z - body_box.0.z) * 0.4
            }
        };
        Some(PlayerTrace {
            distance,
            normal,
            head: head_hit,
            legs,
            arms: self.arm_shot(point),
        })
    }
}

/// Per-client `clientMarkers` ring (`G_StoreClientPosition` / `G_AdjustSingleClientPosition`).
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct PlayerAntilag {
    samples: VecDeque<HitPose>,
}

impl PlayerAntilag {
    /// `G_StoreClientPosition`.
    pub(in crate::vehicles) fn record(&mut self, pose: HitPose) {
        if self
            .samples
            .back()
            .is_some_and(|last| last.time_ms >= pose.time_ms)
        {
            self.samples.pop_back();
        }
        while self.samples.len() >= MAX_PLAYER_ANTILAG_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(pose);
    }

    /// Forget the ring (the client is not `G_AntilagSafe`: dead, limbo, seated, spectating), so a
    /// rewind never spans a respawn teleport.
    pub(in crate::vehicles) fn clear(&mut self) {
        self.samples.clear();
    }

    /// `G_AdjustSingleClientPosition`: origin and view angles lerped between the two markers
    /// around `time_ms`, stance / view height / ground from the nearer one. At or after the newest
    /// marker, or before the oldest, ET leaves the client where it is (`current`).
    pub(in crate::vehicles) fn pose_at(&self, time_ms: i32, current: HitPose) -> HitPose {
        let Some(idx) = self.samples.iter().rposition(|s| s.time_ms <= time_ms) else {
            return current;
        };
        let (Some(older), Some(newer)) = (self.samples.get(idx), self.samples.get(idx + 1)) else {
            return current;
        };
        let span = newer.time_ms - older.time_ms;
        let frac = if span > 0 {
            (time_ms - older.time_ms) as f32 / span as f32
        } else {
            0.0
        };
        let nearest = if newer.time_ms - time_ms < time_ms - older.time_ms {
            newer
        } else {
            older
        };
        HitPose {
            time_ms,
            origin: older.origin.lerp(newer.origin, frac),
            view_angles: Vec3::new(
                lerp_angle(older.view_angles.x, newer.view_angles.x, frac),
                lerp_angle(older.view_angles.y, newer.view_angles.y, frac),
                lerp_angle(older.view_angles.z, newer.view_angles.z, frac),
            ),
            ..*nearest
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(origin: Vec3, yaw: f32) -> HitPose {
        HitPose {
            time_ms: 0,
            origin,
            view_angles: Vec3::new(0.0, yaw, 0.0),
            view_height: 40.0,
            crouch_view_height: 16.0,
            eflags: EntityFlags::empty(),
            pm_flags: PmFlags::empty(),
            on_ground: true,
            prone_legs_offset: 0.0,
        }
    }

    #[test]
    fn standing_body_and_head_boxes() {
        let p = pose(Vec3::ZERO, 180.0);
        // Chest height: body hit at the front face, head not reached.
        let tr = p
            .trace(Vec3::new(-200.0, 0.0, 20.0), Vec3::X, 1000.0)
            .expect("body");
        assert!((tr.distance - 182.0).abs() < 1e-3 && !tr.head);
        assert_eq!(tr.normal, Vec3::NEG_X);
        // Eye height: the head box (z 36..48) sits inside the body box top.
        let tr = p
            .trace(Vec3::new(-200.0, 2.0, 40.0), Vec3::X, 1000.0)
            .expect("head");
        assert!(tr.head);
        // Above the 48 u box: a clean miss (the old 28 u sphere reached z = 52).
        assert!(
            p.trace(Vec3::new(-200.0, 0.0, 50.0), Vec3::X, 1000.0)
                .is_none()
        );
        // Wider than 18 u: miss.
        assert!(
            p.trace(Vec3::new(-200.0, 20.0, 0.0), Vec3::X, 1000.0)
                .is_none()
        );
        // Low shots are leg shots.
        let tr = p
            .trace(Vec3::new(-200.0, 0.0, -20.0), Vec3::X, 1000.0)
            .expect("legs");
        assert!(tr.legs && !tr.head);
    }

    #[test]
    fn crouched_box_ends_under_the_head() {
        let mut p = pose(Vec3::ZERO, 0.0);
        p.pm_flags = PmFlags::DUCKED;
        p.eflags = EntityFlags::CROUCHING;
        let head = p.head_origin();
        assert!((head.z - 20.0).abs() < 1e-3, "{head}");
        assert_eq!(p.body_max_z(head), CROUCH_IDLE_BODYHEIGHT);
        assert!(
            p.trace(Vec3::new(-200.0, 0.0, 35.0), Vec3::X, 1000.0)
                .is_none(),
            "air above a crouched player"
        );
        let tr = p
            .trace(Vec3::new(-200.0, 0.0, 26.0), Vec3::X, 1000.0)
            .expect("crouched head");
        assert!(tr.head);
    }

    #[test]
    fn prone_body_head_and_legs() {
        let mut p = pose(Vec3::ZERO, 0.0);
        p.eflags = EntityFlags::PRONE;
        p.view_height = -8.0;
        // Head 24 u ahead and low; body box -24..-8.
        let head = p.head_origin();
        assert!(head.x > 18.0 && head.z < -2.0 && head.z > -16.0, "{head}");
        assert_eq!(p.body_max_z(head), PRONE_BODYHEIGHT);
        let tr = p
            .trace(Vec3::new(200.0, 0.0, -10.0), Vec3::NEG_X, 1000.0)
            .expect("prone head from the front");
        assert!(tr.head);
        let tr = p
            .trace(Vec3::new(-200.0, 0.0, -18.0), Vec3::X, 1000.0)
            .expect("prone legs from behind");
        assert!(tr.legs && !tr.head);
        assert!((tr.distance - (200.0 - 45.5)).abs() < 1e-3);
        // Waist height of a standing player passes over a prone one.
        assert!(
            p.trace(Vec3::new(-200.0, 0.0, 24.0), Vec3::X, 1000.0)
                .is_none()
        );
    }

    #[test]
    fn headshot_mods_and_icons_follow_mod_table() {
        assert!(mod_is_headshot(mods::MOD_MP40));
        assert!(mod_is_headshot(mods::MOD_K43_SCOPE));
        assert!(!mod_is_headshot(mods::MOD_KNIFE));
        assert!(!mod_is_headshot(mods::MOD_MOBILE_MG42));
        assert!(!mod_is_headshot(mods::MOD_MOBILE_BROWNING));
        assert!(!mod_is_headshot(mods::MOD_MACHINEGUN));
        assert_eq!(mod_weapon_icon(mods::MOD_MACHINEGUN, 0), WP_MOBILE_MG42);
        assert_eq!(mod_weapon_icon(mods::MOD_MP40, 3), 3);
        assert_eq!(
            snap_vector_towards(Vec3::new(1.5, -1.5, 2.2), Vec3::ZERO),
            Vec3::new(1.0, -1.0, 2.0)
        );
    }

    #[test]
    fn antilag_ring_lerps_between_markers() {
        let mut ring = PlayerAntilag::default();
        let mut a = pose(Vec3::ZERO, 350.0);
        a.time_ms = 100;
        let mut b = pose(Vec3::new(100.0, 0.0, 0.0), 10.0);
        b.time_ms = 150;
        b.eflags = EntityFlags::PRONE;
        ring.record(a);
        ring.record(b);
        let current = pose(Vec3::new(500.0, 0.0, 0.0), 0.0);
        let mid = ring.pose_at(140, current);
        assert!((mid.origin.x - 80.0).abs() < 1e-3);
        // `LerpAngle` takes the short way round (350 -> 370), unnormalised like ET.
        let yaw = mid.view_angles.y.rem_euclid(360.0);
        assert!((yaw - 6.0).abs() < 1e-3, "{yaw}");
        assert!(
            mid.eflags.contains(EntityFlags::PRONE),
            "nearest marker's stance"
        );
        assert_eq!(ring.pose_at(200, current), current);
        assert_eq!(ring.pose_at(50, current), current);
        ring.clear();
        assert_eq!(ring.pose_at(140, current), current);
    }
}
