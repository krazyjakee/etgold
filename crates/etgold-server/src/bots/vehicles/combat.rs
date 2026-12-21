//! Vehicle turret/MG aiming, infantry anti-armor decisions, Engineer hull repair, and bailout.

use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_BINOCULARS, WP_DYNAMITE, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE,
    WP_LANDMINE, WP_M7, WP_PANZERFAUST, WP_SATCHEL, WP_SMOKE_MARKER,
};
use etgold_physics::{
    OrientedBox, SeatRole, shortest_deg_delta, vehicle_cannon_muzzle_with_spec,
    vehicle_seat_world_transform_with_spec, vehicle_top_mg_muzzle_with_spec,
};
use glam::{Vec2, Vec3};

use super::super::lifecycle::BotClass;
use super::super::locomotion::{BotDifficulty, look_angles_to};
use super::super::path::BotTeam;
use super::{
    BotVehicleSnapshot, TOP_MG_HEAT_RESUME, TOP_MG_HEAT_STOP, VEHICLE_CRITICAL_HEALTH_PCT,
    VEHICLE_IMMOBILIZED_BAILOUT_MS, oriented_hull_surface_distance_for_bounds,
};
use crate::interest::EntityTeam;
use crate::vehicles::VEHICLE_REPAIR_REACH;

/// Turret / top-MG aiming solution respecting projectile lead, elevation limits, and heat
/// discipline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleAimSolution {
    /// Clamped desired aim angles `[pitch, yaw, 0.0]` in id Tech 3 degrees.
    pub aim_angles_deg: Vec3,
    /// `true` when aligned within tolerance, inside pitch arc limits, and ready to fire.
    pub should_fire: bool,
    /// Computed 3D Z-up aim point (including target velocity lead).
    pub lead_point: Vec3,
}

/// Computes main-cannon turret aim angles with projectile lead (`main_cannon_speed`),
/// elevation arc clamping (`seats[0].pitch_min_deg..=pitch_max_deg`), and fire alignment.
#[must_use]
pub fn compute_tank_cannon_aim(
    vehicle: &BotVehicleSnapshot,
    target_pos: Vec3,
    target_vel: Vec3,
    target_is_vehicle: bool,
    difficulty: BotDifficulty,
) -> VehicleAimSolution {
    let spec = &vehicle.spec;
    let muzzle = vehicle_cannon_muzzle_with_spec(&vehicle.move_state, spec).map_or(
        vehicle.move_state.origin + Vec3::new(0.0, 0.0, 74.0),
        |(m, _)| m,
    );
    let dist = muzzle.distance(target_pos).max(1.0);
    let speed = spec.main_cannon_speed.max(100.0);
    let lead_scale = match difficulty {
        BotDifficulty::Novice => 0.25,
        BotDifficulty::Easy => 0.45,
        BotDifficulty::Normal => 0.65,
        BotDifficulty::Hard => 0.82,
        BotDifficulty::Expert => 0.92,
        BotDifficulty::Master => 0.97,
        BotDifficulty::Insane => 1.0,
    };
    let flight_t = (dist / speed).min(2.5);
    // Aim slightly low against infantry to guarantee explosive splash (`256u`), center on hulls.
    let z_bias = if target_is_vehicle { 0.0 } else { -12.0 };
    let lead_point =
        target_pos + target_vel * (flight_t * lead_scale) + Vec3::new(0.0, 0.0, z_bias);
    let (raw_pitch, yaw) = look_angles_to(muzzle, lead_point);
    let (pitch_min, pitch_max, yaw_min, yaw_max) =
        spec.seats.first().map_or((-22.0, 12.0, None, None), |s| {
            (
                s.pitch_min_deg,
                s.pitch_max_deg,
                s.yaw_min_deg,
                s.yaw_max_deg,
            )
        });
    let clamped_pitch = raw_pitch.clamp(pitch_min, pitch_max);
    let rel_yaw = shortest_deg_delta(vehicle.move_state.hull_angles.y, yaw);
    let yaw_out_of_arc = yaw_min.is_some_and(|min| rel_yaw < min - 4.0)
        || yaw_max.is_some_and(|max| rel_yaw > max + 4.0);
    let out_of_arc = (raw_pitch - clamped_pitch).abs() > 4.0 || yaw_out_of_arc;

    let yaw_err = shortest_deg_delta(vehicle.move_state.turret_yaw, yaw).abs();
    let pitch_err = (vehicle.move_state.turret_pitch - clamped_pitch).abs();
    let fire_tol = if target_is_vehicle { 6.5 } else { 9.0 };
    let should_fire = vehicle.has_main_cannon()
        && vehicle.main_cannon_ready
        && !out_of_arc
        && yaw_err <= fire_tol
        && pitch_err <= fire_tol;

    VehicleAimSolution {
        aim_angles_deg: Vec3::new(clamped_pitch, yaw, 0.0),
        should_fire,
        lead_point,
    }
}

/// Computes mounted top-MG gunner aim angles with elevation clamping and heat discipline so bots
/// burst-fire instead of locking out the MG.
#[must_use]
pub fn compute_tank_top_mg_aim(
    vehicle: &BotVehicleSnapshot,
    target_pos: Vec3,
    target_vel: Vec3,
    cooling_down: &mut bool,
) -> VehicleAimSolution {
    let spec = &vehicle.spec;
    let muzzle = vehicle_top_mg_muzzle_with_spec(&vehicle.move_state, spec).map_or(
        vehicle.move_state.origin + Vec3::new(0.0, 0.0, 96.0),
        |(m, _)| m,
    );
    let lead_point = target_pos + target_vel * 0.05;
    let (raw_pitch, yaw) = look_angles_to(muzzle, lead_point);
    let gunner_seat = spec
        .seats
        .iter()
        .find(|s| s.role == SeatRole::Gunner)
        .or_else(|| spec.seats.get(1))
        .or_else(|| spec.seats.first());
    let (pitch_min, pitch_max, yaw_min, yaw_max) =
        gunner_seat.map_or((-55.0, 18.0, None, None), |s| {
            (
                s.pitch_min_deg,
                s.pitch_max_deg,
                s.yaw_min_deg,
                s.yaw_max_deg,
            )
        });
    let clamped_pitch = raw_pitch.clamp(pitch_min, pitch_max);
    let mg_base_yaw = if spec.top_mg_attached_to_turret() {
        vehicle.move_state.turret_yaw
    } else {
        vehicle.move_state.hull_angles.y
    };
    let rel_yaw = shortest_deg_delta(mg_base_yaw, yaw);
    let yaw_out_of_arc = yaw_min.is_some_and(|min| rel_yaw < min - 5.0)
        || yaw_max.is_some_and(|max| rel_yaw > max + 5.0);
    let out_of_arc = (raw_pitch - clamped_pitch).abs() > 5.0 || yaw_out_of_arc;

    if vehicle.top_mg_overheated || vehicle.top_mg_heat >= TOP_MG_HEAT_STOP {
        *cooling_down = true;
    } else if vehicle.top_mg_heat <= TOP_MG_HEAT_RESUME {
        *cooling_down = false;
    }

    let yaw_err = shortest_deg_delta(vehicle.move_state.top_mg_yaw, yaw).abs();
    let pitch_err = (vehicle.move_state.top_mg_pitch - clamped_pitch).abs();
    let should_fire =
        vehicle.has_top_mg() && !*cooling_down && !out_of_arc && yaw_err <= 8.0 && pitch_err <= 8.0;

    VehicleAimSolution {
        aim_angles_deg: Vec3::new(clamped_pitch, yaw, 0.0),
        should_fire,
        lead_point,
    }
}

/// Infantry decision when encountering an enemy vehicle (Omni-bot `CLASS.VEHICLE_HVY` discipline).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AntiArmorDecision {
    /// Engage the vehicle hull directly using an appropriate anti-armor weapon/ordnance.
    EngageHull { weapon: i32, aim_point: Vec3 },
    /// Small-arms fallback: target an exposed vehicle occupant (Tank Top MG or Truck rear bed).
    TargetExposedOccupant { seat_index: u8, aim_point: Vec3 },
    /// Avoid wasting small-arms SMG fire on an armored tank hull with no exposed crew.
    AvoidArmoredHull,
}

/// Evaluates anti-armor weapon bias for an infantry bot facing `enemy_vehicle`:
/// - Soldiers (`Panzerfaust`/`Bazooka`), Engineers (`M7`/`GPG40`/dynamite/landmines), Field Ops
///   (airstrike/artillery), and Covert Ops (satchel) engage armored hulls with anti-vehicle arms.
/// - Infantry holding only small arms never waste SMG ammo on armored Tank hulls; they target
///   exposed Top MG gunners / truck passengers instead, or seek cover when none are exposed.
#[must_use]
pub fn evaluate_infantry_vs_vehicle(
    bot_origin: Vec3,
    bot_class: BotClass,
    owned_weapons: &[i32],
    enemy_vehicle: &BotVehicleSnapshot,
) -> AntiArmorDecision {
    let spec = &enemy_vehicle.spec;
    let hull_mid_z = (spec.hull_maxs.z * 0.5).clamp(24.0, 48.0);
    let hull_center = enemy_vehicle.move_state.origin + Vec3::new(0.0, 0.0, hull_mid_z);
    let (surf_dist, _) = oriented_hull_surface_distance_for_bounds(
        bot_origin,
        enemy_vehicle.move_state.origin,
        enemy_vehicle.move_state.hull_angles,
        spec.hull_mins,
        spec.hull_maxs,
    );
    let has = |wp: i32| owned_weapons.contains(&wp);

    // Class-appropriate anti-armor ordnance & explosives.
    let anti_armor_wp = match bot_class {
        BotClass::Soldier => {
            if has(WP_PANZERFAUST) {
                Some(WP_PANZERFAUST)
            } else if has(WP_BAZOOKA) {
                Some(WP_BAZOOKA)
            } else {
                None
            }
        }
        BotClass::Engineer => {
            if surf_dist <= 200.0 && has(WP_DYNAMITE) {
                Some(WP_DYNAMITE)
            } else if surf_dist <= 260.0 && has(WP_LANDMINE) {
                Some(WP_LANDMINE)
            } else if has(WP_M7) {
                Some(WP_M7)
            } else if has(WP_GPG40) {
                Some(WP_GPG40)
            } else {
                None
            }
        }
        BotClass::FieldOps => {
            if surf_dist <= 900.0 && has(WP_SMOKE_MARKER) {
                Some(WP_SMOKE_MARKER)
            } else if has(WP_BINOCULARS) {
                Some(WP_BINOCULARS)
            } else {
                None
            }
        }
        BotClass::CovertOps => (surf_dist <= 420.0 && has(WP_SATCHEL)).then_some(WP_SATCHEL),
        BotClass::Medic => None,
    };

    if let Some(weapon) = anti_armor_wp {
        return AntiArmorDecision::EngageHull {
            weapon,
            aim_point: hull_center,
        };
    }

    // Small-arms priority: target any occupied exposed seat (mounted gunner or open passengers).
    for (idx, seat) in spec.seats.iter().enumerate() {
        if !seat.exposed {
            continue;
        }
        if enemy_vehicle.seats.get(idx).and_then(|s| *s).is_some()
            && let Some(pose) =
                vehicle_seat_world_transform_with_spec(&enemy_vehicle.move_state, spec, seat.index)
        {
            return AntiArmorDecision::TargetExposedOccupant {
                seat_index: seat.index,
                aim_point: pose.eye_origin,
            };
        }
    }

    // Hand grenades against armored hulls when no exposed gunner is present and in throwing range
    // (clear of self-splash).
    if enemy_vehicle.is_armored_against_small_arms() && (220.0..=920.0).contains(&surf_dist) {
        let grenade = if has(WP_GRENADE_LAUNCHER) {
            Some(WP_GRENADE_LAUNCHER)
        } else if has(WP_GRENADE_PINEAPPLE) {
            Some(WP_GRENADE_PINEAPPLE)
        } else {
            None
        };
        if let Some(weapon) = grenade {
            return AntiArmorDecision::EngageHull {
                weapon,
                aim_point: hull_center,
            };
        }
    }

    // Soft-skinned vehicles can still be damaged by small arms; armored hulls cannot.
    if !enemy_vehicle.is_armored_against_small_arms() {
        let fallback_wp = owned_weapons.first().copied().unwrap_or(0);
        if fallback_wp > 0 {
            return AntiArmorDecision::EngageHull {
                weapon: fallback_wp,
                aim_point: hull_center,
            };
        }
    }

    AntiArmorDecision::AvoidArmoredHull
}

/// Engineer hull-perimeter crouched repair directive for a damaged friendly vehicle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleRepairDirective {
    /// Target damaged friendly vehicle entity number.
    pub vehicle_entity: i32,
    /// Recommended crouched cover stand position along the oriented hull perimeter.
    pub stand_pos: Vec3,
    /// Aim point on the hull surface for pliers repair.
    pub aim_point: Vec3,
    /// Always `true`: Engineers crouch behind the hull for cover while repairing.
    pub crouch: bool,
    /// `true` when `bot_origin` is already inside [`VEHICLE_REPAIR_REACH`].
    pub in_repair_reach: bool,
    /// Repair urgency score (higher for human-crewed and critically damaged vehicles).
    pub priority: f32,
}

/// Finds the highest-priority damaged friendly vehicle for a nearby bot Engineer to repair from
/// a crouched cover position on the oriented hull perimeter.
#[must_use]
pub fn find_vehicle_repair_directive(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    threat_origin: Option<Vec3>,
    vehicles: &[BotVehicleSnapshot],
    max_search_dist: f32,
) -> Option<VehicleRepairDirective> {
    find_vehicle_repair_directive_iter(
        bot_origin,
        bot_team,
        bot_class,
        threat_origin,
        vehicles.iter(),
        max_search_dist,
    )
}

/// Same as [`find_vehicle_repair_directive`], evaluating only `vehicles[idx]` for `idx` in
/// `indices` without cloning [`BotVehicleSnapshot`] entries.
#[must_use]
pub fn find_vehicle_repair_directive_indexed(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    threat_origin: Option<Vec3>,
    vehicles: &[BotVehicleSnapshot],
    indices: &[usize],
    max_search_dist: f32,
) -> Option<VehicleRepairDirective> {
    find_vehicle_repair_directive_iter(
        bot_origin,
        bot_team,
        bot_class,
        threat_origin,
        indices.iter().filter_map(|&idx| vehicles.get(idx)),
        max_search_dist,
    )
}

fn find_vehicle_repair_directive_iter<'a>(
    bot_origin: Vec3,
    bot_team: BotTeam,
    bot_class: BotClass,
    threat_origin: Option<Vec3>,
    vehicles: impl IntoIterator<Item = &'a BotVehicleSnapshot>,
    max_search_dist: f32,
) -> Option<VehicleRepairDirective> {
    if bot_class != BotClass::Engineer {
        return None;
    }
    let my_team = bot_team.to_entity_team();
    if !matches!(my_team, EntityTeam::Axis | EntityTeam::Allies) {
        return None;
    }

    let mut best: Option<VehicleRepairDirective> = None;
    for v in vehicles {
        if v.move_state.destroyed
            || v.health <= 0
            || v.health >= v.max_health
            || v.team != my_team
            || v.incoming_hazard
        {
            continue;
        }
        let spec = &v.spec;
        let (surf_dist, closest_hull) = oriented_hull_surface_distance_for_bounds(
            bot_origin,
            v.move_state.origin,
            v.move_state.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
        );
        if surf_dist > max_search_dist {
            continue;
        }
        let missing_frac = 1.0 - v.health_fraction();
        let mut priority = 60.0 + missing_frac * 90.0 - surf_dist * 0.05;
        if v.has_human_crew() {
            priority += 45.0;
        }
        if v.is_tracked() || v.has_main_cannon() {
            priority += 15.0;
        }

        // Compute a crouched repair stand spot along the oriented hull perimeter opposite
        // `threat_origin` (or behind the hull tail when no threat direction is known).
        let stand_pos = if let Some(obb) = OrientedBox::new(
            v.move_state.origin,
            v.move_state.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
        ) {
            let away_dir = threat_origin
                .map(|t| {
                    let d = Vec2::new(obb.center.x - t.x, obb.center.y - t.y);
                    if d.length_squared() > 1e-2 {
                        let n = d.normalize();
                        Vec3::new(n.x, n.y, 0.0)
                    } else {
                        -obb.axes[0]
                    }
                })
                .unwrap_or(-obb.axes[0]);
            // Choose whichever principal horizontal hull axis best shields from the threat.
            let proj_fwd = away_dir.dot(obb.axes[0]);
            let proj_left = away_dir.dot(obb.axes[1]);
            let (axis, ext) = if proj_fwd.abs() >= proj_left.abs() {
                (obb.axes[0] * proj_fwd.signum(), obb.half_extents.x)
            } else {
                (obb.axes[1] * proj_left.signum(), obb.half_extents.y)
            };
            let raw = obb.center + axis * (ext + 36.0);
            Vec3::new(raw.x, raw.y, v.move_state.origin.z + 18.0)
        } else {
            closest_hull
        };

        let directive = VehicleRepairDirective {
            vehicle_entity: v.entity_num,
            stand_pos,
            aim_point: closest_hull,
            crouch: true,
            in_repair_reach: surf_dist <= VEHICLE_REPAIR_REACH,
            priority,
        };
        if best.is_none_or(|prev| directive.priority > prev.priority) {
            best = Some(directive);
        }
    }
    best
}

/// Reason a bot crew member should immediately bail out of a vehicle (`+activate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BailoutReason {
    /// Hull HP dropped to critical threshold or vehicle is destroyed.
    CriticalDamage,
    /// Vehicle is flipped on its side/roof or immobilized for too long.
    ImmobilizedOrFlipped,
    /// Incoming airstrike, artillery barrage, or planted satchel charge near the hull.
    IncomingOrdnance,
}

/// Determines whether a seated bot should bail out of `vehicle` to fight on foot or escape.
#[must_use]
pub fn should_bail_out(vehicle: &BotVehicleSnapshot, immobilized_ms: u32) -> Option<BailoutReason> {
    if vehicle.incoming_hazard {
        return Some(BailoutReason::IncomingOrdnance);
    }
    if vehicle.move_state.destroyed
        || (vehicle.max_health > 0
            && vehicle.health * 100 <= vehicle.max_health * VEHICLE_CRITICAL_HEALTH_PCT)
    {
        return Some(BailoutReason::CriticalDamage);
    }
    let flipped = vehicle.move_state.hull_angles.x.abs() > 62.0
        || vehicle.move_state.hull_angles.z.abs() > 62.0
        || vehicle.move_state.ground_normal.z < 0.35;
    if flipped || immobilized_ms >= VEHICLE_IMMOBILIZED_BAILOUT_MS {
        return Some(BailoutReason::ImmobilizedOrFlipped);
    }
    None
}
