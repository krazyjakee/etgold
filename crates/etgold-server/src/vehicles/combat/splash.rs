//! Explosive splash damage, missile detonation, and liquid hazard checks.

mod custom_weapons;
mod ordnance;
mod pliers;

use etgold_physics::{
    CONTENTS_LAVA, CONTENTS_SLIME, CollisionWorld, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_SOLID,
    VehicleType,
};
use glam::Vec3;

use super::super::hitbox::{EV_PLAYER_HIT, HIT_BODYSHOT};
use super::super::ordnance::{
    self as ordnance_mod, ARMORED_HULL_EXPLOSIVE_SCALE, EV_MISSILE_MISS, EV_MISSILE_MISS_LARGE,
    OrdnanceKind, OrdnanceSpec, dir_to_byte, means_of_death as mod_, temp_event_state,
};
use super::super::{NativeVehicleGameHost, ServerVehicle, hull_closest_point};
use super::damage::{DamageCause, GIB_HEALTH, Knockback};
use crate::game_abi::HostCombatEvent;
use crate::interest::EntityTeam;
use crate::territory::TerritoryHostEvent;

/// One explosion's splash (`G_RadiusDamage`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct Blast {
    pub origin: Vec3,
    pub attacker: i32,
    pub attacker_team: EntityTeam,
    pub damage: f32,
    pub radius: f32,
    pub cause: DamageCause,
    pub direct_vehicle: Option<i32>,
    pub tank_splash_scale: f32,
    /// `G_RadiusDamage` `ignore`: the client a missile struck directly (`G_MissileImpact`
    /// "splash damage (doesn't apply to person directly hit)").
    pub ignore: Option<i32>,
}

/// `CanDamage`: true when the blast at `from` reaches a body at `origin`, ignoring `pass`.
fn can_damage_body(world: &dyn CollisionWorld, from: Vec3, origin: Vec3, pass: i32) -> bool {
    const OFFSETS: [Vec3; 7] = [
        Vec3::ZERO,
        Vec3::new(0.0, 0.0, 32.0),
        Vec3::new(0.0, 0.0, -16.0),
        Vec3::new(15.0, 15.0, 0.0),
        Vec3::new(-15.0, 15.0, 0.0),
        Vec3::new(15.0, -15.0, 0.0),
        Vec3::new(-15.0, -15.0, 0.0),
    ];
    OFFSETS.iter().any(|offset| {
        let tr = world.trace_world_and_entities(
            from,
            origin + *offset,
            Vec3::ZERO,
            Vec3::ZERO,
            pass,
            MASK_SOLID,
            false,
        );
        !tr.start_solid && tr.fraction >= 1.0
    })
}

/// Closest point to `point` on `a..b` as `(t along segment, distance)`.
#[cfg(test)]
pub(super) fn segment_distance(a: Vec3, b: Vec3, point: Vec3) -> (f32, f32) {
    let ab = b - a;
    let len_sq = ab.length_squared();
    let t = if len_sq > 1e-6 {
        ((point - a).dot(ab) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (t, (a + ab * t).distance(point))
}

/// Damage scaling applied to explosive blasts against `v`, keeping built-in `tank` and
/// `transport_truck` bit-identical while applying `[health.damage_multipliers]` to custom
/// data-driven vehicles.
fn vehicle_explosive_damage_scale(v: &ServerVehicle, blast: &Blast, is_direct: bool) -> f32 {
    if v.spec.legacy_vehicle_type == Some(VehicleType::Tank) {
        return if is_direct {
            1.0
        } else {
            blast.tank_splash_scale
        };
    }
    if v.spec.legacy_vehicle_type == Some(VehicleType::TransportTruck) {
        return 1.0;
    }
    let m = &v.spec.damage_multipliers;
    if is_direct {
        return m.anti_tank.max(0.0);
    }
    let mult = match blast.cause.mod_id {
        mod_::MOD_PANZERFAUST | mod_::MOD_BAZOOKA => m.anti_tank,
        mod_::MOD_SATCHEL => m.satchel,
        mod_::MOD_LANDMINE => m.landmine,
        mod_::MOD_AIRSTRIKE => m.airstrike,
        mod_::MOD_ARTY => m.artillery,
        _ => m.explosive,
    };
    mult.max(0.0)
}

impl NativeVehicleGameHost {
    /// `G_RadiusDamage`: linear-falloff splash against exposed/nearby players and enemy vehicles.
    pub(in crate::vehicles) fn radius_damage(
        &mut self,
        blast: Blast,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        if !blast.origin.is_finite() || blast.damage.is_nan() || blast.damage <= 0.0 {
            return;
        }
        let radius = if blast.radius.is_finite() {
            blast.radius.max(1.0)
        } else {
            1.0
        };

        let mut player_hits: Vec<(i32, i32, Vec3)> = Vec::new();
        for (&cid, p) in &self.players {
            // Wounded bodies still take splash (`player_die` leaves `takedamage` set) and are
            // gibbed past `GIB_HEALTH`; gibbed bodies are gone.
            if p.spectator || p.health <= GIB_HEALTH || blast.ignore == Some(cid) {
                continue;
            }
            if cid != blast.attacker
                && blast.attacker_team != EntityTeam::Neutral
                && p.team == blast.attacker_team
            {
                continue;
            }
            let mut pass = ENTITYNUM_NONE;
            if let Some(seat) = p.seat
                && let Some(v) = self.vehicle_by_entity(seat.vehicle_entity_num)
            {
                let exposed = v
                    .spec
                    .seats
                    .get(usize::from(seat.seat_index))
                    .is_some_and(|s| s.exposed);
                if !exposed && !v.is_destroyed() {
                    continue;
                }
                pass = v.entity_num;
            }
            let target = p.wire_ps.origin;
            let dist = target.distance(blast.origin);
            if dist.is_nan()
                || dist >= radius
                || !can_damage_body(world, blast.origin, target, pass)
            {
                continue;
            }
            let dmg = (blast.damage * (1.0 - dist / radius)) as i32;
            if dmg > 0 {
                // "push the center of mass higher than the origin so players get knocked into
                // the air more": `dir = currentOrigin - origin; dir[2] += 24`.
                let knock_dir = target - blast.origin + Vec3::new(0.0, 0.0, 24.0);
                player_hits.push((cid, dmg, knock_dir));
            }
        }

        let mut vehicle_hits: Vec<(i32, i32)> = Vec::new();
        for (idx, v) in self.vehicles.iter().enumerate() {
            if v.is_destroyed() || self.is_occupied_friendly_vehicle(idx, blast.attacker_team) {
                continue;
            }
            if blast.direct_vehicle == Some(v.entity_num) {
                let scale = vehicle_explosive_damage_scale(v, &blast, true);
                let dmg = (blast.damage * scale).round() as i32;
                if dmg > 0 {
                    vehicle_hits.push((v.entity_num, dmg));
                }
                continue;
            }
            let Some(closest) = hull_closest_point(v, blast.origin) else {
                continue;
            };
            let dist = closest.distance(blast.origin);
            if dist.is_nan() || dist >= radius {
                continue;
            }
            if dist > 4.0 {
                let toward = (blast.origin - closest).normalize_or_zero();
                let tr = world.trace_world_and_entities(
                    blast.origin,
                    closest + toward * 2.0,
                    Vec3::ZERO,
                    Vec3::ZERO,
                    v.entity_num,
                    MASK_SOLID,
                    false,
                );
                if tr.start_solid || tr.fraction < 1.0 {
                    continue;
                }
            }
            let scale = vehicle_explosive_damage_scale(v, &blast, false);
            let dmg = (blast.damage * (1.0 - dist / radius) * scale) as i32;
            if dmg > 0 {
                vehicle_hits.push((v.entity_num, dmg));
            }
        }

        // Resolve victims in deterministic client order rather than `HashMap` order.
        player_hits.sort_unstable_by_key(|&(cid, _, _)| cid);
        let attacker_is_client = self.players.contains_key(&blast.attacker);
        let mut hit_enemy = false;
        // `G_RadiusDamage`: `DAMAGE_RADIUS`, plus `DAMAGE_HALF_KNOCKBACK` for satchels and mines.
        let half_knockback = matches!(blast.cause.mod_id, mod_::MOD_SATCHEL | mod_::MOD_LANDMINE);
        for (cid, dmg, knock_dir) in player_hits {
            let dealt = self.damage_player_ext(
                cid,
                blast.attacker,
                dmg,
                blast.cause,
                Some(blast.origin),
                Some(Knockback {
                    dir: knock_dir,
                    take: dmg,
                    half: half_knockback,
                }),
                level_time,
                world,
            );
            if attacker_is_client && cid != blast.attacker && dealt > 0 {
                hit_enemy = true;
                self.record_weapon_hit(
                    blast.attacker,
                    cid,
                    blast.cause.weapon,
                    blast.cause.mod_id,
                    false,
                    None,
                );
                // `G_DamageExt` hit sound for the attacker (`hitEventType`): explosives are not
                // `isHeadshot` MODs, so a splash hit on an enemy is always `HIT_BODYSHOT`.
                if let Some(p) = self.players.get_mut(&blast.attacker) {
                    p.add_client_event(EV_PLAYER_HIT, HIT_BODYSHOT);
                }
                self.push_combat_event(HostCombatEvent {
                    attacker: blast.attacker,
                    victim: cid,
                    hit: true,
                    headshot: false,
                    indirect: true,
                    damage: dealt,
                    time_ms: level_time,
                });
            }
        }
        if attacker_is_client && !hit_enemy {
            self.push_combat_event(HostCombatEvent {
                attacker: blast.attacker,
                victim: -1,
                hit: false,
                headshot: false,
                indirect: true,
                damage: 0,
                time_ms: level_time,
            });
        }
        for (entity_num, dmg) in vehicle_hits {
            self.damage_vehicle_by(blast.attacker, entity_num, dmg, level_time, world);
        }
        self.mg42_radius_damage(&blast, world);
        self.world_ents_radius_damage(&blast, level_time, world);
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn detonate(
        &mut self,
        spec: OrdnanceSpec,
        owner: i32,
        team: EntityTeam,
        pos: Vec3,
        normal: Vec3,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        self.detonate_with_hit(
            spec,
            owner,
            team,
            pos,
            normal,
            ENTITYNUM_WORLD,
            level_time,
            world,
        );
    }

    /// `G_ExplodeMissile` with the directly struck entity for direct-impact bonus damage.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn detonate_with_hit(
        &mut self,
        spec: OrdnanceSpec,
        owner: i32,
        team: EntityTeam,
        pos: Vec3,
        normal: Vec3,
        hit_entity: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        if !pos.is_finite() {
            return;
        }
        let normal = if normal.is_finite() && normal.length_squared() > 1e-6 {
            normal.normalize()
        } else {
            Vec3::Z
        };
        let origin = pos + normal * 2.0;
        let miss_event = match spec.kind {
            OrdnanceKind::ArtilleryShell | OrdnanceKind::Spotter => EV_MISSILE_MISS_LARGE,
            _ => EV_MISSILE_MISS,
        };
        let mut es = temp_event_state(0, origin, miss_event, dir_to_byte(normal));
        es.weapon = spec.weapon;
        es.client_num = owner;
        if self.ordnance.spawn_temp_event(es, level_time).is_none() {
            tracing::debug!(
                weapon = spec.weapon,
                "no free entity slot for an explosion event"
            );
        }
        self.explosion_shake(spec.weapon, spec.splash_damage, origin, level_time);
        self.pending_territory_events
            .push(TerritoryHostEvent::Explosion {
                attacker_client_num: owner,
                origin,
                radius: spec.splash_radius,
                damage: spec.splash_damage,
            });
        self.objectives_blast(owner, spec.kind, team, origin);
        self.record_weapon_shot(owner, spec.weapon);
        // G_MissileImpact: the struck client takes the weapon's direct `damage`, and the splash
        // skips them.
        let ignore =
            self.missile_direct_hit(spec, owner, team, hit_entity, -normal, level_time, world);
        let is_tank_shell = spec.kind == OrdnanceKind::TankShell;
        let direct_vehicle =
            (is_tank_shell && self.vehicle_index(hit_entity).is_some()).then_some(hit_entity);
        // Kinetic custom vehicle projectiles with zero splash radius apply direct-hit damage only.
        if is_tank_shell && spec.splash_radius <= 2.0 {
            if let Some(veh_ent) = direct_vehicle {
                if let Some(v_idx) = self.vehicle_index(veh_ent)
                    && !self.is_occupied_friendly_vehicle(v_idx, team)
                {
                    self.damage_vehicle_by(owner, veh_ent, spec.splash_damage, level_time, world);
                }
            } else if self.players.contains_key(&hit_entity) {
                let friendly = self.players.get(&hit_entity).is_some_and(|p| {
                    hit_entity != owner && team != EntityTeam::Neutral && p.team == team
                });
                if !friendly && spec.splash_damage > 0 {
                    let _ = self.damage_player_ext(
                        hit_entity,
                        owner,
                        spec.splash_damage,
                        DamageCause::new(spec.means_of_death, spec.weapon),
                        Some(origin),
                        Some(Knockback {
                            dir: -normal,
                            take: spec.splash_damage,
                            half: false,
                        }),
                        level_time,
                        world,
                    );
                }
            }
            return;
        }
        self.radius_damage(
            Blast {
                origin,
                attacker: owner,
                attacker_team: team,
                damage: spec.splash_damage as f32,
                radius: spec.splash_radius,
                cause: DamageCause::new(spec.means_of_death, spec.weapon),
                direct_vehicle,
                tank_splash_scale: if is_tank_shell {
                    1.0
                } else {
                    ARMORED_HULL_EXPLOSIVE_SCALE
                },
                ignore,
            },
            level_time,
            world,
        );
    }

    /// G_MissileImpact direct damage: a missile with a weaponTable `damage` (rockets, mortar and
    /// artillery shells) that struck a client deals it to them, pushed along the flight `dir`.
    /// Friendly fire stays off. Returns the struck client, whom the splash then skips even when
    /// the hit itself was blocked.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn missile_direct_hit(
        &mut self,
        spec: OrdnanceSpec,
        owner: i32,
        team: EntityTeam,
        hit_entity: i32,
        dir: Vec3,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> Option<i32> {
        let damage = ordnance_mod::impact_damage(spec.kind);
        if damage <= 0 {
            return None;
        }
        let (victim_team, victim_origin) = self
            .players
            .get(&hit_entity)
            .filter(|p| !p.spectator)
            .map(|p| (p.team, p.wire_ps.origin))?;
        if hit_entity != owner && team != EntityTeam::Neutral && victim_team == team {
            return Some(hit_entity);
        }
        let dir = if dir.is_finite() && dir.length_squared() > 1e-6 {
            dir.normalize()
        } else {
            // "stepped on a grenade".
            Vec3::Z
        };
        let dealt = self.damage_player_ext(
            hit_entity,
            owner,
            damage,
            DamageCause::new(spec.means_of_death, spec.weapon),
            Some(victim_origin - dir * 64.0),
            Some(Knockback {
                dir,
                take: damage,
                half: false,
            }),
            level_time,
            world,
        );
        if dealt > 0 && hit_entity != owner && self.players.contains_key(&owner) {
            if let Some(p) = self.players.get_mut(&owner) {
                p.add_client_event(EV_PLAYER_HIT, HIT_BODYSHOT);
            }
            self.push_combat_event(HostCombatEvent {
                attacker: owner,
                victim: hit_entity,
                hit: true,
                headshot: false,
                indirect: false,
                damage: dealt,
                time_ms: level_time,
            });
        }
        Some(hit_entity)
    }

    /// Liquid hazard check respecting `VehicleClass::can_float`: watercraft and amphibious
    /// vehicles survive `CONTENTS_WATER` and are only destroyed by lava or slime, while land
    /// vehicles drown normally.
    pub(in crate::vehicles) fn check_vehicle_liquid_destruction(
        &mut self,
        v_idx: usize,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some(v) = self.vehicles.get(v_idx) else {
            return false;
        };
        if v.dormant || v.is_destroyed() {
            return false;
        }
        if !v.spec.class.can_float() {
            return self.check_vehicle_water_destruction(v_idx, level_time, world);
        }
        let origin = v.move_state.origin;
        let ent_num = v.entity_num;
        let z_low = v.spec.hull_mins.z + 12.0;
        let z_mid = (v.spec.hull_mins.z + v.spec.hull_maxs.z) * 0.5;
        let hazard_mask = CONTENTS_LAVA | CONTENTS_SLIME;
        let in_hazard = [z_low, z_mid].into_iter().any(|dz| {
            let probe = Vec3::new(origin.x, origin.y, origin.z + dz);
            (world.point_contents_world_and_entities(probe, ent_num) & hazard_mask) != 0
        });
        if !in_hazard {
            return false;
        }
        let lethal = v.health.max(1);
        self.damage_vehicle(ent_num, lethal, level_time, world)
    }
}
