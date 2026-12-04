//! Client-side impact points for vehicle cannon shells and top-MG tracers (#88).
//!
//! The server resolves vehicle weapon hits against vehicle hulls and players, but the client only
//! learns that a weapon fired. Tracing the static world alone sent shells through the vehicle
//! they hit and exploded them on the terrain behind it, so the effect trace also ray-tests the
//! other vehicles' oriented hulls and the players visible this frame and keeps the nearest hit.
//!
//! Pure Z-up id Tech 3 math (no Bevy types).

use etgold_cgame::{
    InterpolatedEntity, SOLID_BMODEL, bg_public::ET_PLAYER, builtin_vehicle_registry,
};
use etgold_net::{
    ET_VEHICLE, EntityState, PlayerState, decode_entity_vehicle_def_id, decode_entity_vehicle_seat,
    decode_player_vehicle_seat,
};
use etgold_physics::{
    ClipMap, DynamicVehicleSpec, EntityFlags, MASK_SHOT, STAND_MAXS, STAND_MINS, STAT_HEALTH,
    VehicleDefId, VehicleDefRegistry, VehicleMoveState, VehicleType, angle_vectors, vehicle_spec,
};
use glam::Vec3;

/// Inflation (Quake units) of vehicle collision hulls so impacts land on the visible model
/// (turret, mantlet, mudguards and tracks stick out of the collision box).
pub const VEHICLE_IMPACT_HULL_INFLATE: f32 = 6.0;

/// What a vehicle weapon effect ray struck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShotHitKind {
    /// Static world geometry (or nothing within range).
    World,
    /// Another vehicle's hull.
    Vehicle,
    /// A player's body.
    Player,
}

/// One candidate the effect ray may hit: an oriented box in Z-up world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShotTarget {
    /// Box centre frame origin (vehicle hull origin / player origin).
    pub origin: Vec3,
    /// Box orientation `[pitch, yaw, roll]` in degrees (zero for axis-aligned player boxes).
    pub angles: Vec3,
    /// Local box minimum (`+X` forward, `+Y` left, `+Z` up).
    pub mins: Vec3,
    /// Local box maximum.
    pub maxs: Vec3,
    /// Target category.
    pub kind: ShotHitKind,
}

/// Distance along unit `dir` from `start` at which the ray enters `target`'s oriented box
/// (`0` when it starts inside), or `None` when it misses within `max_t`.
#[must_use]
pub fn ray_target_distance(start: Vec3, dir: Vec3, target: &ShotTarget, max_t: f32) -> Option<f32> {
    if !start.is_finite()
        || !dir.is_finite()
        || !target.origin.is_finite()
        || max_t <= 0.0
        || max_t.is_nan()
    {
        return None;
    }
    let (fwd, right, up) = angle_vectors(target.angles);
    let left = -right;
    let rel = start - target.origin;
    let o = Vec3::new(rel.dot(fwd), rel.dot(left), rel.dot(up));
    let v = Vec3::new(dir.dot(fwd), dir.dot(left), dir.dot(up));
    let (mut t0, mut t1) = (0.0_f32, max_t);
    for axis in 0..3 {
        let (lo, hi) = (target.mins[axis], target.maxs[axis]);
        if v[axis].abs() < 1e-8 {
            if o[axis] < lo || o[axis] > hi {
                return None;
            }
            continue;
        }
        let inv = 1.0 / v[axis];
        let (mut ta, mut tb) = ((lo - o[axis]) * inv, (hi - o[axis]) * inv);
        if ta > tb {
            std::mem::swap(&mut ta, &mut tb);
        }
        t0 = t0.max(ta);
        t1 = t1.min(tb);
        if t0 > t1 {
            return None;
        }
    }
    Some(t0)
}

/// Nearest target hit along the ray within `max_t`.
#[must_use]
#[allow(dead_code)]
pub fn nearest_target_hit(
    start: Vec3,
    dir: Vec3,
    targets: &[ShotTarget],
    max_t: f32,
) -> Option<(f32, ShotHitKind)> {
    targets
        .iter()
        .filter_map(|t| ray_target_distance(start, dir, t, max_t).map(|d| (d, t.kind)))
        .min_by(|a, b| a.0.total_cmp(&b.0))
}

/// Oriented hull box of `vehicle_type` at `origin` / `hull_angles`, inflated to the visible model.
#[must_use]
#[allow(dead_code)]
pub fn vehicle_target(vehicle_type: VehicleType, origin: Vec3, hull_angles: Vec3) -> ShotTarget {
    let spec = vehicle_spec(vehicle_type);
    ShotTarget {
        origin,
        angles: hull_angles,
        mins: spec.hull_mins - Vec3::splat(VEHICLE_IMPACT_HULL_INFLATE),
        maxs: spec.hull_maxs + Vec3::splat(VEHICLE_IMPACT_HULL_INFLATE),
        kind: ShotHitKind::Vehicle,
    }
}

/// Oriented hull box of any data-driven [`DynamicVehicleSpec`] at `origin` / `hull_angles`,
/// inflated to the visible model.
#[must_use]
pub fn vehicle_target_for_spec(
    spec: &DynamicVehicleSpec,
    origin: Vec3,
    hull_angles: Vec3,
) -> ShotTarget {
    ShotTarget {
        origin,
        angles: hull_angles,
        mins: spec.hull_mins - Vec3::splat(VEHICLE_IMPACT_HULL_INFLATE),
        maxs: spec.hull_maxs + Vec3::splat(VEHICLE_IMPACT_HULL_INFLATE),
        kind: ShotHitKind::Vehicle,
    }
}

/// Player bounding box from `entityState_t::solid` (standing box when not packed).
fn player_box(es: &EntityState) -> (Vec3, Vec3) {
    if es.solid > 0 && es.solid != SOLID_BMODEL {
        let s = es.solid as u32;
        let x = (s & 255) as f32;
        let zd = ((s >> 8) & 255) as f32;
        let zu = ((s >> 16) & 255) as f32 - 32.0;
        if x > 0.0 && zu > -zd {
            return (Vec3::new(-x, -x, -zd), Vec3::new(x, x, zu));
        }
    }
    (STAND_MINS, STAND_MAXS)
}

/// Cached shot target for a frame, tagged with the vehicle that must ignore it (the vehicle's own
/// hull or a crew member seated inside it) so multiple shots reuse a single entity scan (#123).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameShotTarget {
    /// Oriented world-space bounding box.
    pub target: ShotTarget,
    /// Vehicle entity number that cannot hit this target (self or own crew).
    pub owner_vehicle: Option<i32>,
}

/// Collect all vehicle and live player targets for this frame into reusable `out` storage,
/// clearing `out` first so multiple vehicle shots share one scan without per-shot allocations.
pub fn collect_frame_shot_targets_into(
    rendered: &[InterpolatedEntity],
    registry: &VehicleDefRegistry,
    local_vehicle: Option<(i32, &DynamicVehicleSpec, &VehicleMoveState)>,
    local_ps: Option<&PlayerState>,
    out: &mut Vec<FrameShotTarget>,
) {
    out.clear();
    for ent in rendered {
        if !ent.origin.is_finite() || !ent.angles.is_finite() {
            continue;
        }
        if ent.e_type == ET_VEHICLE {
            if let Some((num, spec, state)) = local_vehicle
                && num == ent.number
            {
                out.push(FrameShotTarget {
                    target: vehicle_target_for_spec(spec, state.origin, state.hull_angles),
                    owner_vehicle: Some(ent.number),
                });
                continue;
            }
            let Some(def_id) = decode_entity_vehicle_def_id(&ent.state).map(VehicleDefId) else {
                continue;
            };
            let Some(spec) = registry.get_spec(def_id) else {
                continue;
            };
            out.push(FrameShotTarget {
                target: vehicle_target_for_spec(spec, ent.origin, ent.angles),
                owner_vehicle: Some(ent.number),
            });
        } else if ent.e_type == ET_PLAYER {
            let dead =
                EntityFlags::from_bits_truncate(ent.e_flags as u32).contains(EntityFlags::DEAD);
            if dead {
                continue;
            }
            let owner_vehicle =
                decode_entity_vehicle_seat(&ent.state).map(|seat| seat.vehicle_entity_num);
            let (mins, maxs) = player_box(&ent.state);
            out.push(FrameShotTarget {
                target: ShotTarget {
                    origin: ent.origin,
                    angles: Vec3::ZERO,
                    mins,
                    maxs,
                    kind: ShotHitKind::Player,
                },
                owner_vehicle,
            });
        }
    }
    if let Some(ps) = local_ps
        && decode_player_vehicle_seat(ps).is_none()
        && ps.pm_type == 0
        && ps.stats[STAT_HEALTH] > 0
        && ps.origin.is_finite()
    {
        out.push(FrameShotTarget {
            target: ShotTarget {
                origin: ps.origin,
                angles: Vec3::ZERO,
                mins: STAND_MINS,
                maxs: STAND_MAXS,
                kind: ShotHitKind::Player,
            },
            owner_vehicle: None,
        });
    }
}

/// Collect the vehicles and live players a weapon fired by vehicle `shooter` may hit, at the
/// poses drawn this frame. `local_vehicle` overrides the interpolated pose of the vehicle the
/// local player drives (drawn at its predicted pose); `local_ps` adds the local player's own
/// body when on foot.
#[must_use]
#[allow(dead_code)]
pub fn collect_shot_targets(
    shooter: i32,
    rendered: &[InterpolatedEntity],
    local_vehicle: Option<(i32, &VehicleMoveState)>,
    local_ps: Option<&PlayerState>,
) -> Vec<ShotTarget> {
    let registry = builtin_vehicle_registry();
    let local = local_vehicle.and_then(|(num, state)| {
        let def_id = VehicleDefId::from_vehicle_type(state.vehicle_type);
        registry.get_spec(def_id).map(|spec| (num, spec, state))
    });
    let mut frame_targets = Vec::new();
    collect_frame_shot_targets_into(rendered, registry, local, local_ps, &mut frame_targets);
    frame_targets
        .into_iter()
        .filter(|entry| entry.owner_vehicle != Some(shooter))
        .map(|entry| entry.target)
        .collect()
}

/// Impact point of a vehicle weapon ray fired by `shooter`: the nearest of the static world
/// (`MASK_SHOT`) and `targets` (ignoring targets owned by `shooter`), out to `range`.
#[must_use]
pub fn vehicle_shot_impact_from_frame(
    clip: Option<&ClipMap>,
    shooter: i32,
    start: Vec3,
    dir: Vec3,
    range: f32,
    targets: &[FrameShotTarget],
) -> (Vec3, ShotHitKind) {
    let dir = dir.normalize_or_zero();
    let end = start + dir * range;
    let world_t = clip.map_or(range, |c| {
        let tr = c.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SHOT);
        if tr.end_pos.is_finite() {
            start.distance(tr.end_pos).min(range)
        } else {
            range
        }
    });
    let hit = targets
        .iter()
        .filter(|entry| entry.owner_vehicle != Some(shooter))
        .filter_map(|entry| {
            ray_target_distance(start, dir, &entry.target, world_t).map(|d| (d, entry.target.kind))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0));
    match hit {
        Some((t, kind)) => (start + dir * t, kind),
        None => (start + dir * world_t, ShotHitKind::World),
    }
}

/// Impact point of a vehicle weapon ray: the nearest of the static world (`MASK_SHOT`) and the
/// collected `targets`, out to `range`.
#[must_use]
#[allow(dead_code)]
pub fn vehicle_shot_impact(
    clip: Option<&ClipMap>,
    start: Vec3,
    dir: Vec3,
    range: f32,
    targets: &[ShotTarget],
) -> (Vec3, ShotHitKind) {
    let dir = dir.normalize_or_zero();
    let end = start + dir * range;
    let world_t = clip.map_or(range, |c| {
        let tr = c.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SHOT);
        if tr.end_pos.is_finite() {
            start.distance(tr.end_pos).min(range)
        } else {
            range
        }
    });
    match nearest_target_hit(start, dir, targets, world_t) {
        Some((t, kind)) => (start + dir * t, kind),
        None => (start + dir * world_t, ShotHitKind::World),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_stops_on_the_vehicle_it_hits_not_the_terrain_behind() {
        // Tank at x = 1000 facing +Y; shell fired along +X from the origin, 40 units up.
        let target = vehicle_target(
            VehicleType::Tank,
            Vec3::new(1000.0, 0.0, 0.0),
            Vec3::new(0.0, 90.0, 0.0),
        );
        let (impact, kind) = vehicle_shot_impact(
            None,
            Vec3::new(0.0, 0.0, 40.0),
            Vec3::X,
            24_000.0,
            &[target],
        );
        assert_eq!(kind, ShotHitKind::Vehicle);
        // Rotated 90 deg, the hull's 70-unit half width (+6 inflation) faces the shooter.
        let half_w = vehicle_spec(VehicleType::Tank).hull_maxs.y + VEHICLE_IMPACT_HULL_INFLATE;
        assert!((impact.x - (1000.0 - half_w)).abs() < 1e-2, "{impact:?}");

        // A miss above the hull falls through to the world / range end.
        let (impact, kind) =
            vehicle_shot_impact(None, Vec3::new(0.0, 0.0, 400.0), Vec3::X, 5000.0, &[target]);
        assert_eq!(kind, ShotHitKind::World);
        assert!((impact.x - 5000.0).abs() < 1e-2);

        // A nearer player in front of the tank takes the hit; a target beyond the world hit
        // (here: range limit) never does.
        let player = ShotTarget {
            origin: Vec3::new(500.0, 0.0, 24.0),
            angles: Vec3::ZERO,
            mins: STAND_MINS,
            maxs: STAND_MAXS,
            kind: ShotHitKind::Player,
        };
        let hit = nearest_target_hit(
            Vec3::new(0.0, 0.0, 40.0),
            Vec3::X,
            &[target, player],
            24_000.0,
        );
        assert_eq!(hit.map(|h| h.1), Some(ShotHitKind::Player));
        assert!(nearest_target_hit(Vec3::new(0.0, 0.0, 40.0), Vec3::X, &[target], 900.0).is_none());
    }

    #[test]
    fn oriented_boxes_follow_hull_yaw_and_reject_bad_input() {
        // Diagonal hull: a ray along the hull axis but 106 units to its side crosses the
        // axis-aligned world bounds yet misses the oriented box.
        let diag = vehicle_target(VehicleType::Tank, Vec3::ZERO, Vec3::new(0.0, 45.0, 0.0));
        let along = Vec3::new(1.0, 1.0, 0.0).normalize();
        let side_ray = ray_target_distance(Vec3::new(-400.0, -550.0, 30.0), along, &diag, 2000.0);
        assert!(side_ray.is_none());
        let centre_ray = ray_target_distance(Vec3::new(-400.0, -400.0, 30.0), along, &diag, 2000.0);
        // Enters the rear face: 565.7 units to the centre minus the 154-unit inflated rear extent.
        let rear = -vehicle_spec(VehicleType::Tank).hull_mins.x + VEHICLE_IMPACT_HULL_INFLATE;
        let expected_t = 400.0 * std::f32::consts::SQRT_2 - rear;
        assert!(
            centre_ray.is_some_and(|t| (t - expected_t).abs() < 0.5),
            "{centre_ray:?}"
        );
        // Starting inside reports distance zero; non-finite input never hits.
        assert_eq!(
            ray_target_distance(Vec3::new(0.0, 0.0, 30.0), Vec3::X, &diag, 10.0),
            Some(0.0)
        );
        assert!(ray_target_distance(Vec3::NAN, Vec3::X, &diag, 10.0).is_none());
        // Packed player bbox (`x = 15, zd = 24, zu = 16`) unpacks; garbage falls back to standing.
        let es = EntityState {
            solid: 15 | (24 << 8) | ((16 + 32) << 16),
            ..Default::default()
        };
        assert_eq!(
            player_box(&es),
            (Vec3::new(-15.0, -15.0, -24.0), Vec3::new(15.0, 15.0, 16.0))
        );
        let bmodel = EntityState {
            solid: SOLID_BMODEL,
            ..Default::default()
        };
        assert_eq!(player_box(&bmodel), (STAND_MINS, STAND_MAXS));
    }

    #[test]
    fn frame_shot_targets_ignore_shooter_and_own_crew_while_reusing_buffer() {
        let targets = vec![
            FrameShotTarget {
                target: vehicle_target(VehicleType::Tank, Vec3::ZERO, Vec3::ZERO),
                owner_vehicle: Some(10),
            },
            FrameShotTarget {
                target: ShotTarget {
                    origin: Vec3::new(200.0, 0.0, 24.0),
                    angles: Vec3::ZERO,
                    mins: STAND_MINS,
                    maxs: STAND_MAXS,
                    kind: ShotHitKind::Player,
                },
                owner_vehicle: Some(10),
            },
            FrameShotTarget {
                target: vehicle_target(VehicleType::Tank, Vec3::new(800.0, 0.0, 0.0), Vec3::ZERO),
                owner_vehicle: Some(11),
            },
        ];
        // Shooter 10 ignores its own hull and seated crew, striking vehicle 11 instead.
        let (impact, kind) = vehicle_shot_impact_from_frame(
            None,
            10,
            Vec3::new(0.0, 0.0, 30.0),
            Vec3::X,
            5000.0,
            &targets,
        );
        assert_eq!(kind, ShotHitKind::Vehicle);
        assert!(impact.x > 500.0 && impact.x < 800.0, "{impact:?}");

        // Shooter 11 firing just outside vehicle 10's inflated hull (`max x = 150`) strikes its
        // crew at `x = 200`.
        let (_, kind_other) = vehicle_shot_impact_from_frame(
            None,
            11,
            Vec3::new(160.0, 0.0, 30.0),
            Vec3::X,
            5000.0,
            &targets,
        );
        assert_eq!(kind_other, ShotHitKind::Player);
    }
}
