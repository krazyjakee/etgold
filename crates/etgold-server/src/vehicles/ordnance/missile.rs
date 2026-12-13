//! g_missile.c `G_RunMissile` / `G_MissileImpact` / `G_BounceMissile` for live ordnance:
//! `EF_BOUNCE | EF_BOUNCE_HALF` bounces (x0.35, stop below 40 u/s), bouncing ordnance colliding
//! with player bodies, rifle grenades arming 750 ms after launch, and missiles passing through
//! the sky and re-entering instead of vanishing (#37-#39, #42), and the falling whistle of
//! descending mortar shells (`EV_MISSILE_FALLING`).

use etgold_net::TrajectoryType;
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, ENTITYNUM_WORLD, SURF_NOIMPACT, SURF_SKY, snap_vector,
};
use glam::Vec3;

use super::airstrike::EV_MISSILE_FALLING;
use super::projectiles::{
    LiveOrdnance, MASK_MISSILESHOT, Motion, OrdnanceKind, Path, ProjectileHitBody,
    REBASE_INTERVAL_MS,
};

/// `MAX_MAP_SIZE`: sky re-entry traces and the world-space limit of a missile in the sky.
const MAX_MAP_SIZE: f32 = 65_536.0;
/// G_BounceMissile: `EF_BOUNCE | EF_BOUNCE_HALF` ("a third type of bounce") keeps 35 % of the
/// reflected velocity.
const BOUNCE_HALF_SCALE: f32 = 0.35;
/// G_BounceMissile: "grenades on movers get scaled back much earlier" (any ground entity other
/// than the world, including none while airborne).
const OFF_WORLD_SCALE: f32 = 0.5;
/// G_BounceMissile: a bounce off a walkable plane (`normal[2] > 0.2`) slower than 40 u/s stops.
const STOP_SPEED_SQ: f32 = 40.0 * 40.0;
const WALKABLE_NORMAL_Z: f32 = 0.2;
/// G_BounceMissile `WEAPON_TYPE_RIFLENADE`: a bounce more than 750 ms after launch
/// (`nextthink - level.time < 3250` with the 4000 ms fuse) explodes; a rifle grenade that comes to
/// rest earlier explodes 750 ms after launch.
pub(in crate::vehicles) const RIFLE_GRENADE_ARM_MS: i32 = 750;
/// MissileGroundCheck: a throwable with nothing solid this far below it has no ground entity.
const GROUND_CHECK_DIST: f32 = 4.0;
/// G_RunMissile: a shell only starts whistling where the sky is more than this far above the
/// ground (`BG_GetSkyHeightAtPoint - BG_GetGroundHeightAtPoint > 1024`).
const FALLING_MIN_SKY_GAP: f32 = 1_024.0;
/// G_RunMissile: `EV_MISSILE_FALLING` once the trace 16 frame-steps ahead hits something.
const FALLING_LOOKAHEAD_STEPS: f32 = 16.0;

/// weaponTable `damage` of the missile: direct impact damage `G_MissileImpact` deals to the
/// struck client (`G_Damage(other, .., ent->damage, ..)`), whose splash then skips that client.
/// Panzerfaust / bazooka 400, mortar 250, artillery (the spotter round keeps it too) 400.
/// Grenades, rifle grenades, charges and canisters have none and bounce off players instead.
pub(in crate::vehicles) const fn impact_damage(kind: OrdnanceKind) -> i32 {
    match kind {
        OrdnanceKind::Rocket | OrdnanceKind::ArtilleryShell | OrdnanceKind::SpotterShell => 400,
        OrdnanceKind::MortarShell => 250,
        _ => 0,
    }
}

/// One collision of a missile sweep (`trace_t`), from the world trace or a player body.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MissileHit {
    fraction: f32,
    end_pos: Vec3,
    normal: Vec3,
    entity: i32,
    surface_flags: u32,
}

/// G_BounceMissile velocity for `EF_BOUNCE | EF_BOUNCE_HALF`: reflect `velocity` on the plane
/// `normal`, keep 35 %, and halve again when the ground entity is not the world.
pub(in crate::vehicles) fn bounce_velocity(velocity: Vec3, normal: Vec3, on_world: bool) -> Vec3 {
    let mut delta = velocity - normal * (2.0 * velocity.dot(normal));
    delta *= BOUNCE_HALF_SCALE;
    if !on_world {
        delta *= OFF_WORLD_SCALE;
    }
    delta
}

/// G_BounceMissile stop test: slow on a walkable plane, or blocked at the very start of the
/// sweep (rifle grenades excepted).
pub(in crate::vehicles) fn bounce_stops(
    delta: Vec3,
    normal: Vec3,
    fraction: f32,
    rifle_grenade: bool,
) -> bool {
    (normal.z > WALKABLE_NORMAL_Z && delta.length_squared() < STOP_SPEED_SQ)
        || (fraction <= 0.0 && !rifle_grenade)
}

/// Outward normal of the face of the box `mins..maxs` that `point` (on its surface) lies on.
fn box_face_normal(point: Vec3, mins: Vec3, maxs: Vec3) -> Vec3 {
    let faces = [
        ((point.x - mins.x).abs(), Vec3::NEG_X),
        ((maxs.x - point.x).abs(), Vec3::X),
        ((point.y - mins.y).abs(), Vec3::NEG_Y),
        ((maxs.y - point.y).abs(), Vec3::Y),
        ((point.z - mins.z).abs(), Vec3::NEG_Z),
        ((maxs.z - point.z).abs(), Vec3::Z),
    ];
    faces
        .iter()
        .filter(|(d, _)| d.is_finite())
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(Vec3::Z, |&(_, n)| n)
}

/// `true` while something solid lies within [`GROUND_CHECK_DIST`] below the body.
fn ground_below(world: &dyn CollisionWorld, origin: Vec3, (mins, maxs): (Vec3, Vec3)) -> bool {
    let tr = world.trace_world_and_entities(
        origin,
        origin - Vec3::new(0.0, 0.0, GROUND_CHECK_DIST),
        mins,
        maxs,
        ENTITYNUM_NONE,
        MASK_MISSILESHOT,
        false,
    );
    tr.start_solid || tr.fraction < 1.0
}

/// G_RunMissile while `count` is set (the missile went through a sky surface): it follows its
/// trajectory without colliding, is freed outside the world or when it would re-enter through
/// anything but sky, and resumes normal flight once back below the sky with ground beneath.
fn fly_in_sky(o: &mut LiveOrdnance, target: Vec3, world: &dyn CollisionWorld) -> Motion {
    if target.x.abs() > MAX_MAP_SIZE || target.y.abs() > MAX_MAP_SIZE || target.z > MAX_MAP_SIZE {
        return Motion::Lost;
    }
    let up = world.trace_world_and_entities(
        target,
        Vec3::new(target.x, target.y, MAX_MAP_SIZE),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_MISSILESHOT,
        false,
    );
    // Above everything (or inside the sky brush itself): keep flying.
    if up.start_solid || up.fraction >= 1.0 {
        o.origin = target;
        return Motion::Moving;
    }
    // "only re-enter through a skybox".
    if up.surface_flags & SURF_SKY == 0 {
        return Motion::Lost;
    }
    let down = world.trace_world_and_entities(
        target,
        Vec3::new(target.x, target.y, -MAX_MAP_SIZE),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_MISSILESHOT,
        false,
    );
    // "is ent under the ground limit".
    if down.fraction >= 1.0 {
        return Motion::Lost;
    }
    o.origin = target;
    // "is ent above the sky limit": keep flying, else "back in the world".
    if down.surface_flags & SURF_SKY == 0 {
        o.in_sky = false;
        // "back in the world": `count2 = 1`, the shell is coming down.
        o.fall_stage = 1;
    }
    Motion::Moving
}

/// Height of the first surface straight up (`up`) or down from `point`, else the world limit
/// (`BG_GetSkyHeightAtPoint` / `BG_GetGroundHeightAtPoint` without a tracemap).
fn column_height(world: &dyn CollisionWorld, point: Vec3, up: bool) -> f32 {
    let limit = if up { MAX_MAP_SIZE } else { -MAX_MAP_SIZE };
    let tr = world.trace_world_and_entities(
        point,
        Vec3::new(point.x, point.y, limit),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_MISSILESHOT,
        false,
    );
    if tr.start_solid || tr.fraction >= 1.0 {
        limit
    } else {
        tr.end_pos.z
    }
}

/// G_RunMissile mortar whistle (`count2`): once a mortar shell is descending where the sky is
/// more than 1024 units above the ground, it raises `EV_MISSILE_FALLING` a single time when a
/// trace 16 frame-steps further along its path (from `origin`, the previous position, through
/// `target`) hits something other than a `SURF_NOIMPACT` surface.
fn mortar_falling_whistle(o: &mut LiveOrdnance, target: Vec3, world: &dyn CollisionWorld) {
    if o.spec.kind != OrdnanceKind::MortarShell || o.fall_stage >= 2 {
        return;
    }
    if o.fall_stage == 0 {
        // `count2 = currentOrigin[2] > origin[2]`, only under a high enough sky.
        if o.origin.z > target.z
            && column_height(world, target, true) - column_height(world, target, false)
                > FALLING_MIN_SKY_GAP
        {
            o.fall_stage = 1;
        }
        return;
    }
    if o.path.tr_type == TrajectoryType::Linear {
        o.push_event(EV_MISSILE_FALLING, 0);
        o.fall_stage = 2;
        return;
    }
    let ahead = target + (target - o.origin) * FALLING_LOOKAHEAD_STEPS;
    if !ahead.is_finite() {
        return;
    }
    let (mins, maxs) = o.spec.kind.bounds();
    let tr =
        world.trace_world_and_entities(target, ahead, mins, maxs, o.owner, MASK_MISSILESHOT, false);
    if tr.fraction < 1.0 && tr.surface_flags & SURF_NOIMPACT == 0 {
        o.push_event(EV_MISSILE_FALLING, 0);
        o.fall_stage = 2;
    }
}

/// G_BounceMissile on `hit` for an `EF_BOUNCE | EF_BOUNCE_HALF` missile.
fn bounce(
    o: &mut LiveOrdnance,
    hit: &MissileHit,
    prev_ms: i32,
    now: i32,
    surface_velocity: Vec3,
) -> Motion {
    let rifle_grenade = o.spec.kind == OrdnanceKind::RifleGrenade;
    // "boom after 750 msecs" (`effect1Time`: has bounced).
    if rifle_grenade && now.saturating_sub(o.spawned_ms) > RIFLE_GRENADE_ARM_MS {
        return Motion::Impact {
            pos: hit.end_pos,
            normal: hit.normal,
            hit_entity: hit.entity,
        };
    }
    let normal = if hit.normal.is_finite() && hit.normal.length_squared() > 1e-6 {
        hit.normal.normalize()
    } else {
        Vec3::Z
    };
    // Reflect and test for rest in the contact surface's frame.
    let hit_ms = prev_ms + (now.saturating_sub(prev_ms) as f32 * hit.fraction) as i32;
    let velocity = o.path.velocity(hit_ms) - surface_velocity;
    let impact_speed = (-velocity.dot(normal)).max(0.0);
    o.origin = hit.end_pos;
    if velocity == Vec3::ZERO && surface_velocity == Vec3::ZERO {
        // "bounces without any velocity do not constitute proper bounces".
        o.path = Path::gravity(hit.end_pos + normal, Vec3::ZERO, now);
        return Motion::Moving;
    }
    // "record this for mover pushing".
    if normal.z > WALKABLE_NORMAL_Z {
        o.ground_entity = hit.entity;
    }
    let mut delta = bounce_velocity(velocity, normal, o.ground_entity == ENTITYNUM_WORLD);
    if bounce_stops(delta, normal, hit.fraction, rifle_grenade) {
        o.path = Path::stationary(hit.end_pos, now);
        if rifle_grenade {
            // "explode one 750msecs after launchtime".
            o.fuse_at_ms = Some(o.spawned_ms.saturating_add(RIFLE_GRENADE_ARM_MS));
        }
        return Motion::Stopped {
            surface_flags: hit.surface_flags,
            impact_speed,
        };
    }
    if !delta.is_finite() {
        return Motion::Lost;
    }
    delta += surface_velocity;
    snap_vector(&mut delta);
    let mut base = hit.end_pos + normal;
    snap_vector(&mut base);
    o.origin = base;
    o.path = Path::gravity(base, delta, now);
    Motion::Bounced {
        surface_flags: hit.surface_flags,
        impact_speed,
    }
}

/// G_RunMissile for one live missile, charge or canister: sweep from `o.origin` to its
/// trajectory position at `now` against the world and the player `bodies` (never the owner),
/// bounce `EF_BOUNCE` ordnance off whatever it meets (players included), pass through sky
/// surfaces, and report impacts of everything else.
pub(in crate::vehicles) fn step_missile(
    o: &mut LiveOrdnance,
    now: i32,
    world: &dyn CollisionWorld,
    bodies: &[ProjectileHitBody],
    surface_velocity: impl Fn(i32, Vec3) -> Vec3,
) -> Motion {
    let prev_ms = o.last_step_ms;
    o.last_step_ms = now;
    if !o.path.is_moving() || now <= prev_ms {
        return Motion::Moving;
    }
    let kind = o.spec.kind;
    let (mins, maxs) = kind.bounds();
    // MissileGroundCheck (throwables only).
    if kind.throwable() && !ground_below(world, o.origin, (mins, maxs)) {
        o.ground_entity = ENTITYNUM_NONE;
    }
    // "ignore body": a throwable that came to a stop no longer collides with players.
    if kind.throwable() && o.path.delta == Vec3::ZERO {
        o.bodies_ignored = true;
    }
    let target = o.path.position(now);
    if !target.is_finite() || !o.origin.is_finite() || target.z < -MAX_MAP_SIZE {
        return Motion::Lost;
    }
    if o.in_sky {
        return fly_in_sky(o, target, world);
    }
    mortar_falling_whistle(o, target, world);

    let tr = world.trace_world_and_entities(
        o.origin,
        target,
        mins,
        maxs,
        o.pass_entity,
        MASK_MISSILESHOT,
        false,
    );
    let seg = target - o.origin;
    let seg_len = seg.length();
    let dir = if seg_len > 1e-4 {
        seg / seg_len
    } else {
        Vec3::NEG_Z
    };

    // `CONTENTS_BODY` is part of `MASK_MISSILESHOT`; the owner is always skipped (`r.ownerNum`).
    let mut body_hit = None;
    if seg_len > 1e-4 && !o.bodies_ignored {
        let max_t = if tr.start_solid {
            0.0
        } else {
            seg_len * tr.fraction
        };
        for body in bodies {
            if body.client == o.owner {
                continue;
            }
            let (bmin, bmax) = (body.mins - maxs, body.maxs - mins);
            if let Some(t) = crate::vehicles::ray_aabb_distance(o.origin, dir, bmin, bmax, max_t)
                && body_hit.is_none_or(|(b, _, _, _)| t < b)
            {
                body_hit = Some((t, body.client, bmin, bmax));
            }
        }
    }

    let hit = if let Some((t, client, bmin, bmax)) = body_hit {
        let end_pos = o.origin + dir * t;
        MissileHit {
            fraction: t / seg_len,
            end_pos,
            // Missiles that explode report the reverse travel direction (the direct hit's
            // knockback); bouncing ones reflect off the struck face of the body box.
            normal: if kind.bounces() {
                box_face_normal(end_pos, bmin, bmax)
            } else {
                -dir
            },
            entity: client,
            surface_flags: 0,
        }
    } else if tr.start_solid || tr.all_solid {
        MissileHit {
            fraction: 0.0,
            end_pos: o.origin,
            normal: if kind.bounces() { Vec3::Z } else { -dir },
            entity: tr.entity_num,
            surface_flags: tr.surface_flags,
        }
    } else if tr.fraction >= 1.0 {
        o.origin = target;
        if now.saturating_sub(o.path.time) >= REBASE_INTERVAL_MS {
            o.path = Path {
                base: target,
                delta: o.path.velocity(now),
                time: now,
                ..o.path
            };
        }
        return Motion::Moving;
    } else {
        MissileHit {
            fraction: tr.fraction,
            end_pos: tr.end_pos,
            normal: tr.plane_normal,
            entity: tr.entity_num,
            surface_flags: tr.surface_flags,
        }
    };

    if hit.surface_flags & SURF_SKY != 0 && !kind.corpse_contents() {
        // "goes through sky": keep flying on the same trajectory above the skybox.
        o.origin = hit.end_pos;
        o.in_sky = true;
        return Motion::Moving;
    }
    if hit.surface_flags & SURF_NOIMPACT != 0 {
        // "never explode or bounce on sky".
        return Motion::Lost;
    }
    if kind.bounces() {
        // G_MissileImpact: `(!other->takedamage || !ent->damage) && EF_BOUNCE` -> bounce (every
        // bouncing weapon has no impact damage, so players are bounced off too).
        let velocity = surface_velocity(hit.entity, hit.end_pos);
        return bounce(o, &hit, prev_ms, now, velocity);
    }
    o.origin = hit.end_pos;
    Motion::Impact {
        pos: hit.end_pos,
        normal: hit.normal,
        hit_entity: if hit.entity == ENTITYNUM_NONE {
            ENTITYNUM_WORLD
        } else {
            hit.entity
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounce_keeps_35_percent_and_halves_off_the_world() {
        let v = Vec3::new(300.0, 0.0, -400.0);
        let on_world = bounce_velocity(v, Vec3::Z, true);
        assert!((on_world - Vec3::new(105.0, 0.0, 140.0)).length() < 1e-3);
        let airborne = bounce_velocity(v, Vec3::Z, false);
        assert!((airborne - Vec3::new(52.5, 0.0, 70.0)).length() < 1e-3);
        // A wall reverses the normal component only.
        let wall = bounce_velocity(Vec3::new(500.0, 100.0, 0.0), Vec3::NEG_X, true);
        assert!((wall - Vec3::new(-175.0, 35.0, 0.0)).length() < 1e-3);
    }

    #[test]
    fn bounce_stops_below_40_on_walkable_planes_or_when_blocked_at_start() {
        let slow = Vec3::new(30.0, 0.0, 20.0);
        assert!(bounce_stops(slow, Vec3::Z, 0.5, false));
        assert!(!bounce_stops(slow, Vec3::X, 0.5, false), "walls never stop");
        assert!(!bounce_stops(
            Vec3::new(40.0, 0.0, 1.0),
            Vec3::Z,
            0.5,
            false
        ));
        assert!(bounce_stops(
            Vec3::new(400.0, 0.0, 0.0),
            Vec3::X,
            0.0,
            false
        ));
        assert!(
            !bounce_stops(Vec3::new(400.0, 0.0, 0.0), Vec3::X, 0.0, true),
            "rifle grenades keep bouncing when blocked at the start"
        );
    }

    #[test]
    fn moving_surface_keeps_its_velocity_through_a_bounce_and_stop() {
        use crate::interest::EntityTeam;
        use crate::vehicles::ordnance::{Launch, ordnance_spec};

        let surface = Vec3::new(-90., 0., 0.);
        let hit = MissileHit {
            fraction: 0.5,
            end_pos: Vec3::ZERO,
            normal: Vec3::Z,
            entity: 128,
            surface_flags: 0,
        };
        let mut item = LiveOrdnance::new(
            200,
            ordnance_spec(etgold_physics::bg_classes::WP_GRENADE_LAUNCHER).unwrap(),
            0,
            EntityTeam::Axis,
            Launch {
                start: Vec3::Z * 20.,
                path: Path::gravity(Vec3::Z * 20., surface - Vec3::Z * 400., 0),
            },
            0,
        );
        assert!(matches!(
            bounce(&mut item, &hit, 0, 100, surface),
            Motion::Bounced { .. }
        ));
        assert_eq!(item.path.delta.x, surface.x);
        assert!(matches!(
            bounce(&mut item, &hit, 100, 400, surface),
            Motion::Stopped { .. }
        ));
        assert_eq!(item.ground_entity, hit.entity);
        assert!(!item.path.is_moving());
    }

    #[test]
    fn impact_damage_follows_the_weapon_table() {
        assert_eq!(impact_damage(OrdnanceKind::Rocket), 400);
        assert_eq!(impact_damage(OrdnanceKind::MortarShell), 250);
        assert_eq!(impact_damage(OrdnanceKind::ArtilleryShell), 400);
        assert_eq!(impact_damage(OrdnanceKind::SpotterShell), 400);
        for kind in [
            OrdnanceKind::Grenade,
            OrdnanceKind::RifleGrenade,
            OrdnanceKind::Dynamite,
            OrdnanceKind::SmokeMarker,
            OrdnanceKind::TankShell,
        ] {
            assert_eq!(impact_damage(kind), 0, "{kind:?}");
        }
    }

    #[test]
    fn body_face_normals_point_out_of_the_struck_face() {
        let (mins, maxs) = (Vec3::new(-20.0, -20.0, -28.0), Vec3::new(20.0, 20.0, 42.0));
        assert_eq!(
            box_face_normal(Vec3::new(-20.0, 3.0, 0.0), mins, maxs),
            Vec3::NEG_X
        );
        assert_eq!(
            box_face_normal(Vec3::new(5.0, 20.0, 1.0), mins, maxs),
            Vec3::Y
        );
        assert_eq!(
            box_face_normal(Vec3::new(1.0, 2.0, 42.0), mins, maxs),
            Vec3::Z
        );
        assert_eq!(
            box_face_normal(Vec3::splat(f32::NAN), mins, maxs),
            Vec3::Z,
            "degenerate input falls back to up"
        );
    }
}
