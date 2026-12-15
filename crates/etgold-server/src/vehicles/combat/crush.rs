//! Vehicles running over infantry (`script_mover_blocked` / `G_MoverPush` -> `MOD_CRUSH`).
//!
//! Native-host players are not linked into the collision world, so `vmove` never sees them and
//! a moving hull simply sweeps over anyone in its path; the oriented-hull trace then lets the
//! embedded player walk back out (#87). Like the stock W:ET tank (`G_Damage(other, ent, ent,
//! NULL, NULL, 9999, 0, MOD_CRUSH)`), a hull that moves into a player on foot crushes them.
//! Without friendly fire (Native servers), teammates and spawn-shielded players are pushed along
//! with the hull instead (`G_TryPushingEntity`). When the world blocks that push the hull is
//! blocked like a stock mover (`G_MoverPush` failing): it returns to its pre-move pose and stops,
//! so it never clips through a pinned teammate.
//!
//! Downed bodies (wounded or in limbo, any team) are gibbed like ET's `script_mover_blocked`
//! gibs wounded clients and `ET_CORPSE`s. No-friendly-fire only protects living teammates: a
//! teammate's body is treated as a corpse, so it never blocks the hull and cannot be revived.

use etgold_physics::{
    CollisionWorld, ENTITYNUM_WORLD, MASK_PLAYERSOLID, OrientedBox, STAND_MAXS, STAND_MINS,
    angle_vectors, shortest_deg_delta, vehicle_local_to_world,
};
use glam::Vec3;

use super::super::NativeVehicleGameHost;
use super::super::ordnance::means_of_death::MOD_CRUSH;
use super::damage::{DamageCause, GIB_HEALTH};

/// `G_Damage(..., 9999, ...)`: always lethal, and a take above 190 gibs (no revive).
const CRUSH_DAMAGE: i32 = 9999;
/// Horizontal hull travel (units) in one step below which a hull does not crush anyone
/// (suspension settling and float noise on a parked vehicle).
const MIN_CRUSH_TRAVEL: f32 = 0.25;
/// Hull yaw change (degrees) in one step below which a hull does not crush anyone.
const MIN_CRUSH_TURN_DEG: f32 = 0.05;
/// Player box shrink (units) so a body merely flush against the hull is not crushed.
const CRUSH_CONTACT_SHRINK: f32 = 1.0;

/// Hull pose of a vehicle before a `vmove` step
/// (see [`NativeVehicleGameHost::crush_players_under_vehicle`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct HullPose {
    pub origin: Vec3,
    pub angles: Vec3,
}

/// Rigidly carry world point `point` from hull pose `from` to hull pose `to`.
fn carry_point(from: HullPose, to: HullPose, point: Vec3) -> Vec3 {
    let (forward, right, up) = angle_vectors(from.angles);
    let rel = point - from.origin;
    let local = Vec3::new(rel.dot(forward), -rel.dot(right), rel.dot(up));
    vehicle_local_to_world(to.origin, to.angles, local)
}

/// `true` when the player box `[mins, maxs]` at `origin` penetrates `hull` (flush contact and
/// standing on top do not count).
fn penetrates(hull: &OrientedBox, origin: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    let shrink = Vec3::splat(CRUSH_CONTACT_SHRINK);
    let (lo, hi) = (mins + shrink, maxs - shrink);
    if lo.cmpge(hi).any() {
        return false;
    }
    hull.trace(origin, origin, lo, hi, 1, false).start_solid
}

impl NativeVehicleGameHost {
    /// Crush (or push aside) players on foot the hull of `vehicle_idx` moved into while stepping
    /// from `before` to its current pose. Call after the hull's `vmove` + `link_entity`.
    ///
    /// Returns `true` when a player the hull may not crush could not be pushed: the hull has then
    /// been put back at `before` with its horizontal velocity cleared, and the caller must re-link
    /// it (and re-sync occupants).
    #[must_use]
    pub(in crate::vehicles) fn crush_players_under_vehicle(
        &mut self,
        vehicle_idx: usize,
        before: HullPose,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some(v) = self.vehicles.get(vehicle_idx) else {
            return false;
        };
        if !v.is_present() || v.is_destroyed() {
            return false;
        }
        let after = HullPose {
            origin: v.move_state.origin,
            angles: v.move_state.hull_angles,
        };
        let travel = (after.origin - before.origin).truncate().length();
        let turn = shortest_deg_delta(before.angles.y, after.angles.y).abs();
        if !(travel >= MIN_CRUSH_TRAVEL || turn >= MIN_CRUSH_TURN_DEG)
            || !travel.is_finite()
            || !turn.is_finite()
        {
            return false;
        }
        let (mins, maxs) = (v.spec.hull_mins, v.spec.hull_maxs);
        let (Some(hull_before), Some(hull_after)) = (
            OrientedBox::new(before.origin, before.angles, mins, maxs),
            OrientedBox::new(after.origin, after.angles, mins, maxs),
        ) else {
            return false;
        };
        let vehicle_ent = v.entity_num;
        // `script_mover_blocked` credits the mover; credit the driver behind the controls.
        let driver = v
            .spec
            .seats
            .iter()
            .enumerate()
            .filter(|(_, seat)| seat.role.is_driver())
            .find_map(|(idx, _)| v.occupants.get(idx).copied().flatten());

        let hull_radius = mins.abs().max(maxs.abs()).length();
        // Conservative radius bounding the standard standing/crouching/prone player box
        // (`(-18,-18,-24)..(18,18,48)` has corner distance ~54.33u).
        const STAND_PLAYER_RADIUS: f32 = 56.0;

        let mut hits: Vec<(i32, Vec3)> = Vec::new();
        for (&cid, p) in &self.players {
            if p.spectator || p.health <= GIB_HEALTH || p.seat.is_some() {
                continue;
            }
            // Riding on the deck / roof: carried, never crushed.
            if p.pm_ps.ground_entity_num == vehicle_ent {
                continue;
            }
            let origin = p.pm_ps.origin;
            if !origin.is_finite() {
                continue;
            }
            let (p_mins, p_maxs) = if p.pm_ps.maxs.z > p.pm_ps.mins.z {
                (p.pm_ps.mins, p.pm_ps.maxs)
            } else {
                (STAND_MINS, STAND_MAXS)
            };
            let p_radius = if p_mins.cmpge(STAND_MINS).all() && p_maxs.cmple(STAND_MAXS).all() {
                STAND_PLAYER_RADIUS
            } else {
                p_mins.abs().max(p_maxs.abs()).length()
            };
            let broad_r = hull_radius + p_radius;
            if origin.distance_squared(after.origin) > broad_r * broad_r {
                continue;
            }
            if !penetrates(&hull_after, origin, p_mins, p_maxs)
                || penetrates(&hull_before, origin, p_mins, p_maxs)
            {
                continue;
            }
            hits.push((cid, origin));
        }
        // Deterministic order regardless of `HashMap` iteration.
        hits.sort_unstable_by_key(|&(cid, _)| cid);

        let mut blocked = false;
        for (cid, origin) in hits {
            let Some((team, downed)) = self.players.get(&cid).map(|p| (p.team, p.health <= 0))
            else {
                continue;
            };
            // `damage_player` gibs (EV_GIB_PLAYER + limbo) on the > 190 take.
            let crushed = (downed || !self.is_friendly_vehicle(vehicle_idx, team))
                && self.damage_player(
                    cid,
                    driver.unwrap_or(ENTITYNUM_WORLD),
                    CRUSH_DAMAGE,
                    DamageCause::new(MOD_CRUSH, 0),
                    Some(after.origin),
                    level_time,
                    world,
                ) > 0;
            if crushed {
                tracing::debug!(
                    victim = cid,
                    vehicle = vehicle_ent,
                    driver = ?driver,
                    "player crushed by vehicle"
                );
                continue;
            }
            if downed {
                // Bodies are never pushed along and never block the hull.
                continue;
            }
            if !self.push_player_with_hull(cid, origin, before, after, vehicle_ent, world) {
                blocked = true;
            }
        }
        if blocked && let Some(v) = self.vehicles.get_mut(vehicle_idx) {
            v.move_state.origin = before.origin;
            v.move_state.hull_angles = before.angles;
            v.move_state.velocity.x = 0.0;
            v.move_state.velocity.y = 0.0;
            tracing::debug!(
                vehicle = vehicle_ent,
                "vehicle blocked by a player it cannot crush"
            );
        }
        blocked
    }

    /// `G_TryPushingEntity`: move a player the hull may not crush along with the hull's motion.
    /// Returns `false` (player left in place) when the world blocks the push.
    fn push_player_with_hull(
        &mut self,
        client: i32,
        origin: Vec3,
        before: HullPose,
        after: HullPose,
        vehicle_ent: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some(p) = self.players.get_mut(&client) else {
            return true;
        };
        let carried = carry_point(before, after, origin);
        // Keep the player's height: the hull pushes sideways, it does not lift or bury anyone.
        let target = Vec3::new(carried.x, carried.y, origin.z);
        if !target.is_finite() {
            return false;
        }
        let (mins, maxs) = if p.pm_ps.maxs.z > p.pm_ps.mins.z {
            (p.pm_ps.mins, p.pm_ps.maxs)
        } else {
            (STAND_MINS, STAND_MAXS)
        };
        let tr = world.trace_world_and_entities(
            origin,
            target,
            mins,
            maxs,
            vehicle_ent,
            MASK_PLAYERSOLID,
            false,
        );
        if tr.start_solid || tr.all_solid || tr.fraction < 1.0 {
            return false;
        }
        p.pm_ps.origin = target;
        p.wire_ps.origin = target;
        true
    }
}

#[cfg(test)]
mod tests {
    use glam::Vec3;

    use super::{HullPose, carry_point, penetrates};
    use etgold_physics::{OrientedBox, STAND_MAXS, STAND_MINS};

    #[test]
    fn carry_point_follows_hull_translation_and_yaw() {
        let before = HullPose {
            origin: Vec3::ZERO,
            angles: Vec3::ZERO,
        };
        let moved = HullPose {
            origin: Vec3::new(10.0, 0.0, 0.0),
            angles: Vec3::ZERO,
        };
        let p = carry_point(before, moved, Vec3::new(160.0, 0.0, 24.0));
        assert!((p - Vec3::new(170.0, 0.0, 24.0)).length() < 1e-3);

        let turned = HullPose {
            origin: Vec3::ZERO,
            angles: Vec3::new(0.0, 90.0, 0.0),
        };
        let p = carry_point(before, turned, Vec3::new(100.0, 0.0, 24.0));
        assert!((p - Vec3::new(0.0, 100.0, 24.0)).length() < 1e-3);
    }

    #[test]
    fn flush_contact_does_not_penetrate_but_overlap_does() {
        let hull = OrientedBox::new(
            Vec3::ZERO,
            Vec3::ZERO,
            Vec3::new(-148.0, -70.0, 0.0),
            Vec3::new(144.0, 70.0, 104.0),
        )
        .expect("finite hull");
        // Flush against the nose (player box min x = 144).
        assert!(!penetrates(
            &hull,
            Vec3::new(162.0, 0.0, 24.0),
            STAND_MINS,
            STAND_MAXS
        ));
        // Standing on the roof.
        assert!(!penetrates(
            &hull,
            Vec3::new(0.0, 0.0, 128.0),
            STAND_MINS,
            STAND_MAXS
        ));
        // Nose driven 10 units into the player.
        assert!(penetrates(
            &hull,
            Vec3::new(152.0, 0.0, 24.0),
            STAND_MINS,
            STAND_MAXS
        ));
    }
}
