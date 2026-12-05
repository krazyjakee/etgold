use std::sync::Arc;

use etgold_net::{EntityState, TrajectoryType};
use etgold_physics::bg_classes::{
    PC_COVERTOPS, WP_LANDMINE, WP_MORTAR_SET, WP_PANZERFAUST, WP_SATCHEL, WP_SATCHEL_DET,
};
use etgold_physics::vehicle::definition::{
    DynamicVehicleWeaponSpec, VehicleWeaponFireMode, vehicle_seat_weapon_muzzle_with_spec,
};
use etgold_physics::{
    CONTENTS_LAVA, CONTENTS_SLIME, CollisionWorld, ENTITYNUM_NONE, ENTITYNUM_WORLD, EntityFlags,
    MASK_SHOT, MASK_SOLID, PmFlags, STAND_MAXS, STAND_MINS, VehicleType, angle_vectors,
    footstep_for_surface, snap_vector, weapon_entry,
};
use glam::Vec3;

use super::super::hitbox::{EV_PLAYER_HIT, HIT_BODYSHOT};
use super::super::host::xp_stats::{SK_EXPLOSIVES_AND_CONSTRUCTION, SK_MILITARY_INTELLIGENCE};
use super::super::objective_feedback::{DYNAMITE_DEFUSED, DYNAMITE_PLANTED};
use super::super::ordnance::{
    self, ARMORED_HULL_EXPLOSIVE_SCALE, EV_GRENADE_BOUNCE, EV_MISSILE_MISS, EV_MISSILE_MISS_LARGE,
    Launch, LiveOrdnance, MAX_LANDMINES_PER_TEAM, MAX_ORDNANCE_PER_CLIENT, Motion, OrdnanceKind,
    OrdnanceSpec, Path, PlayerBody, StrikeKind, dir_to_byte, means_of_death as mod_,
    temp_event_state,
};
use super::super::player::{PC_ENGINEER, WP_PLIERS};
use super::super::vehicle_state::{
    VEHICLE_WEAPON_MAX_RANGE, VehicleSoundEvent, VehicleSoundKind, VehicleWeaponSlotState,
};
use super::super::{
    NativeVehicleGameHost, ServerVehicle, hull_closest_point, ray_aabb_distance,
    sync_pmove_weapon_state, weapon_slot,
};
use super::damage::{DamageCause, GIB_HEALTH, Knockback};
use crate::game_abi::HostCombatEvent;
use crate::interest::EntityTeam;

/// `CH_BREAKABLE_DIST`: `Weapon_Engineer` only works on a charge whose trace hit point lies
/// within this distance of the eye.
const CH_BREAKABLE_DIST: f32 = 64.0;
/// `HINT_DISARM` (`hintType_t` = 39): engineer pliers on a charge, with arm/defuse progress.
const HINT_DISARM: i32 = 39;
/// g_weapon.c weapFireTable resting bounding box of dynamite and satchels (the box the
/// `trap_EngineerTrace` eye trace hits), relative to the charge origin.
const DYNAMITE_TRACE_MINS: Vec3 = Vec3::new(-12.0, -12.0, 0.0);
const DYNAMITE_TRACE_MAXS: Vec3 = Vec3::new(12.0, 12.0, 20.0);
/// g_weapon.c weapFireTable resting bounding box of a landmine.
const LANDMINE_TRACE_MINS: Vec3 = Vec3::new(-16.0, -16.0, 0.0);
const LANDMINE_TRACE_MAXS: Vec3 = Vec3::new(16.0, 16.0, 16.0);
/// g_weapon.c `SATCHEL_DISARM_RATE` / `SATCHEL_TASK_COMPLETED` (`G_DisarmSatchel`).
const SATCHEL_DISARM_PROGRESS_PER_HIT: i32 = 3;
const SATCHEL_DISARM_COMPLETED: i32 = 250;
/// g_weapon.c:Weapon_Engineer `DYNAMITE_ARM_RATE` / `DYNAMITE_ARMED_COMPLETED`.
const ARM_PROGRESS_PER_HIT: i32 = 7;
/// g_weapon.c:Weapon_Engineer `LANDMINE_ARM_RATE` (about 1.05 s of pliers to arm).
const LANDMINE_ARM_PROGRESS_PER_HIT: i32 = 12;
/// `DYNAMITE_DISARM_RATE` / `LANDMINE_DISARM_RATE`.
const DEFUSE_PROGRESS_PER_HIT: i32 = 3;
/// `DYNAMITE_DISARMED_COMPLETED`.
const DYNAMITE_DEFUSE_COMPLETED: i32 = 248;
/// `LANDMINE_TASK_COMPLETED` (landmine arm and defuse).
const LANDMINE_DEFUSE_COMPLETED: i32 = 250;
const DYNAMITE_FUSE_MS: i32 = 30_000;
/// g_missile.c:LandMinePostTrigger: blast delay after the last player steps off a triggered mine.
const LANDMINE_TRIGGER_DELAY_MS: i32 = 300;
/// g_missile.c `LANDMINE_TRIGGER_DIST`: trigger sphere radius around the mine (sEntWillTriggerMine).
const LANDMINE_TRIGGER_DIST: f32 = 64.0;
/// sEntWillTriggerMine: players more than this far above or below the mine never set it off.
const LANDMINE_TRIGGER_MAX_DZ: f32 = 45.0;
/// g_weapon.c:G_ArmLandmine `nextthink = level.time + 2000` -> G_LandminePrime.
const LANDMINE_PRIME_DELAY_MS: i32 = 2_000;
/// g_teammapdata.c:G_CheckSpottedLandMines runs every 500 ms (`lastMapSpottedMinesUpdate`).
const LANDMINE_SPOT_INTERVAL_MS: i32 = 500;
/// G_CheckSpottedLandMines: `count2 += 50` per pass, revealed at 250.
const LANDMINE_SPOT_PER_PASS: i32 = 50;
const LANDMINE_SPOT_COMPLETED: i32 = 250;
/// g_teammapdata.c `BINOCULAR_ANGLE` (full frustum angle in degrees).
const BINOCULAR_ANGLE_DEG: f32 = 13.3;
/// `HINT_LANDMINE` (`hintType_t` = 44): covert ops binocular spotting progress.
const HINT_LANDMINE: i32 = 44;
const BOUNCE_SOUND_COOLDOWN_MS: i32 = 160;

/// Standard id Tech 3 `DEFAULT_GRAVITY` (units/s²) scaled by custom weapon `gravity_scale`.
const CUSTOM_PROJECTILE_GRAVITY: f32 = 800.0;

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
/// data-driven vehicles (#168).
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
        // `misc_mg42` guns and tripods (S3).
        self.mg42_radius_damage(&blast, world);
        // `func_explosive` and brush world entities (#200).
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
        self.pending_territory_events.push(format!(
            "explosion:{owner}:{:.2}:{:.2}:{:.2}:{:.1}:{}",
            origin.x, origin.y, origin.z, spec.splash_radius, spec.splash_damage
        ));
        // Dynamite (and satchels where allowed) destroy enemy map objectives in reach (S2).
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
        let damage = ordnance::impact_damage(spec.kind);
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

    pub(in crate::vehicles) fn launch_ordnance(
        &mut self,
        client: i32,
        spec: OrdnanceSpec,
        fuse_ms: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((eye, angles, team, origin)) = self
            .players
            .get(&client)
            .filter(|p| !p.spectator && p.health > 0)
            .map(|p| {
                (
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    p.pm_ps.view_angles,
                    p.team,
                    p.pm_ps.origin,
                )
            })
        else {
            return;
        };
        if self.ordnance.owned_ordnance(client) >= MAX_ORDNANCE_PER_CLIENT {
            tracing::debug!(client, "ordnance cap reached; shot discarded");
            return;
        }
        if spec.kind == OrdnanceKind::Landmine
            && self
                .ordnance
                .live
                .iter()
                .filter(|o| o.spec.kind == OrdnanceKind::Landmine && o.team == team)
                .count()
                >= MAX_LANDMINES_PER_TEAM
        {
            self.ordnance.notify(
                client,
                "cp \"Your team has too many landmines placed.\"".to_owned(),
            );
            return;
        }
        let Some(launch) = ordnance::launch(spec.kind, eye, angles, level_time, world) else {
            return;
        };
        let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
            tracing::warn!(client, "ordnance entity pool exhausted; shot discarded");
            return;
        };
        let mut o = LiveOrdnance::new(entity_num, spec, client, team, launch, level_time);
        o.thrower_origin = origin;
        let (fuse, expire) = match spec.kind {
            OrdnanceKind::Grenade => {
                let fuse = if fuse_ms > 0 {
                    fuse_ms.min(4_000)
                } else {
                    2_500
                };
                (Some(fuse), fuse + 1_000)
            }
            OrdnanceKind::RifleGrenade => (Some(4_000), 5_000),
            // weapFireTable: rockets explode after 20 s (removed quietly above the sky); mortar
            // shells have no fuse and fly until they hit something or leave the world.
            OrdnanceKind::Rocket => (Some(20_000), 21_000),
            OrdnanceKind::MortarShell => (None, 30_000),
            OrdnanceKind::Dynamite => (None, 60_000),
            OrdnanceKind::Landmine => (None, 120_000),
            OrdnanceKind::Satchel => (None, 300_000),
            // Smoke marker calls the bomber at 1.5 s and burns through warning + run + tail.
            OrdnanceKind::SmokeMarker => (Some(1_500), 10_000),
            OrdnanceKind::SmokeBomb => (None, 30_000),
            OrdnanceKind::Spotter
            | OrdnanceKind::SpotterShell
            | OrdnanceKind::ArtilleryShell
            | OrdnanceKind::TankShell => (None, 6_000),
        };
        o.fuse_at_ms = fuse.map(|f| level_time.saturating_add(f));
        o.expire_at_ms = level_time.saturating_add(expire);
        o.armed = spec.kind == OrdnanceKind::Satchel;
        self.ordnance.live.push(o);
    }

    fn player_bodies(&self) -> Vec<PlayerBody> {
        let mut bodies: Vec<PlayerBody> = self
            .players
            .iter()
            .filter(|(_, p)| !p.spectator && p.health > 0 && p.seat.is_none())
            .map(|(&client, p)| {
                let (mins, maxs) = if p.pm_ps.maxs.z > p.pm_ps.mins.z {
                    (p.pm_ps.mins, p.pm_ps.maxs)
                } else {
                    (STAND_MINS, STAND_MAXS)
                };
                PlayerBody {
                    client,
                    mins: p.wire_ps.origin + mins,
                    maxs: p.wire_ps.origin + maxs,
                }
            })
            .collect();
        bodies.sort_unstable_by_key(|b| b.client);
        bodies
    }

    /// g_missile.c:sEntWillTriggerMine: a player body (alive or wounded, not in limbo or gibbed)
    /// whose origin is within `LANDMINE_TRIGGER_DIST` of the mine and less than 45 units above
    /// or below it (jumping over a mine does not set it off).
    fn player_will_trigger_mine(p: &super::super::player::NativePlayer, mine: Vec3) -> bool {
        if p.spectator
            || p.seat.is_some()
            || p.health <= GIB_HEALTH
            || p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
        {
            return false;
        }
        let d = mine - p.wire_ps.origin;
        d.length_squared() <= LANDMINE_TRIGGER_DIST * LANDMINE_TRIGGER_DIST
            && d.z.abs() < LANDMINE_TRIGGER_MAX_DZ
    }

    /// Bodies on the mine of `team` planted by `owner`.
    ///
    /// `arming` (G_LandmineThink, a primed mine): enemies, the planter and occupied enemy
    /// vehicles set it off. Native servers run without friendly fire, so teammates never do
    /// (owner decision); the planter does, as in ET, and is kept safe while arming by the 2 s
    /// prime delay. Otherwise (LandminePostThink, a triggered mine): anyone still on it holds it.
    fn landmine_occupied(&self, mine: Vec3, team: EntityTeam, owner: i32, arming: bool) -> bool {
        let player = self.players.iter().any(|(&client, p)| {
            (!arming || p.team != team || client == owner)
                && Self::player_will_trigger_mine(p, mine)
        });
        if player {
            return true;
        }
        self.vehicles.iter().enumerate().any(|(idx, v)| {
            !v.is_destroyed()
                && (!arming || !self.is_friendly_vehicle(idx, team))
                && v.has_any_occupant()
                && hull_closest_point(v, mine).is_some_and(|c| c.distance(mine) <= 16.0)
        })
    }

    /// g_teammapdata.c:G_SetupFrustum_ForBinoculars + G_VisibleFromBinoculars: `point` lies in
    /// the binocular frustum from `eye` and nothing solid blocks the line to it.
    fn visible_from_binoculars(
        world: &dyn CollisionWorld,
        viewer: i32,
        eye: Vec3,
        view_angles: Vec3,
        point: Vec3,
    ) -> bool {
        let (forward, right, up) = angle_vectors(view_angles);
        let (xs, xc) = (BINOCULAR_ANGLE_DEG.to_radians() * 0.5).sin_cos();
        let d = point - eye;
        let inside = [
            forward * xs + right * xc,
            forward * xs - right * xc,
            forward * xs + up * xc,
            forward * xs - up * xc,
        ]
        .iter()
        .all(|n| n.dot(d) > 0.0);
        if !inside || !world.in_pvs(eye, point) {
            return false;
        }
        // Mines are not linked for traces: aim just above the disc and accept a hit right at it.
        let target = point + Vec3::new(0.0, 0.0, 4.0);
        let tr = world.trace_world_and_entities(
            eye,
            target,
            Vec3::ZERO,
            Vec3::ZERO,
            viewer,
            MASK_SHOT,
            false,
        );
        !tr.start_solid && (tr.fraction >= 1.0 || tr.end_pos.distance(target) <= 8.0)
    }

    /// g_teammapdata.c:G_CheckSpottedLandMines: every 500 ms each living covert ops looking
    /// through binoculars adds 50 spotting progress to the armed enemy mines in view; at 250 the
    /// mine is revealed (`modelindex2`) to everyone with the `PM_MINES` popup
    /// (`G_PopupMessageForMines`). XP is not ported.
    fn spot_landmines(&mut self, level_time: i32, world: &dyn CollisionWorld) {
        if level_time.saturating_sub(self.ordnance.last_mine_spot_ms) < LANDMINE_SPOT_INTERVAL_MS {
            return;
        }
        self.ordnance.last_mine_spot_ms = level_time;
        if !self
            .ordnance
            .live
            .iter()
            .any(|o| o.spec.kind == OrdnanceKind::Landmine && o.armed && !o.spotted)
        {
            return;
        }
        let mut spotters: Vec<(i32, EntityTeam, Vec3, Vec3)> = self
            .players
            .iter()
            .filter(|(_, p)| {
                !p.spectator
                    && p.health > 0
                    && p.seat.is_none()
                    && matches!(p.team, EntityTeam::Axis | EntityTeam::Allies)
                    && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    && p.player_class == PC_COVERTOPS
                    && p.pm_ps.eflags.contains(EntityFlags::ZOOMING)
            })
            .map(|(&client, p)| {
                (
                    client,
                    p.team,
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    p.pm_ps.view_angles,
                )
            })
            .collect();
        spotters.sort_unstable_by_key(|s| s.0);
        for (client, team, eye, angles) in spotters {
            if !eye.is_finite() {
                continue;
            }
            let mut hint = None;
            let mut revealed: Vec<Vec3> = Vec::new();
            for o in &mut self.ordnance.live {
                if o.spec.kind != OrdnanceKind::Landmine
                    || !o.armed
                    || o.triggered
                    || o.spotted
                    || o.team == team
                    || !Self::visible_from_binoculars(world, client, eye, angles, o.origin)
                {
                    continue;
                }
                o.spotter = Some((client, level_time));
                o.spot_progress =
                    (o.spot_progress + LANDMINE_SPOT_PER_PASS).min(LANDMINE_SPOT_COMPLETED);
                if o.spot_progress >= LANDMINE_SPOT_COMPLETED {
                    o.spotted = true;
                    revealed.push(o.origin);
                }
                hint = Some((level_time, o.spot_progress));
            }
            if let Some(hint) = hint {
                self.ordnance.mine_spot_hints.insert(client, hint);
            }
            // `effect2Time`: the spotter's enemy (the mine's team).
            let mine_team = if team == EntityTeam::Axis {
                EntityTeam::Allies
            } else {
                EntityTeam::Axis
            };
            for origin in revealed {
                self.mines_spotted_popup(client, mine_team, origin, level_time);
                self.ordnance
                    .notify(client, "cp \"Landmine revealed\"".to_owned());
                self.add_skill_points(client, SK_MILITARY_INTELLIGENCE, 2.0, "spotting a landmine");
            }
        }
    }

    /// Per-frame ordnance upkeep: temp events, projectiles, charges, packs and queued strikes.
    pub(in crate::vehicles) fn run_ordnance(
        &mut self,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        self.tick_custom_vehicle_weapons(level_time, world);
        if self.ordnance.live.is_empty()
            && self.ordnance.packs.is_empty()
            && self.ordnance.planes.is_empty()
            && self.ordnance.temp_events.is_empty()
            && self.ordnance.strikes.is_empty()
        {
            return;
        }
        {
            let pool = &mut self.ordnance.pool;
            self.ordnance.temp_events.retain(|t| {
                let keep = t.expire_at_ms > level_time;
                if !keep {
                    pool.free(t.state.number, level_time);
                }
                keep
            });
            self.ordnance.planes.retain(|p| {
                let keep = p.expire_at_ms > level_time;
                if !keep {
                    pool.free(p.entity_num, level_time);
                }
                keep
            });
        }

        self.spot_landmines(level_time, world);
        let bodies = self.player_bodies();
        let mut detonations: Vec<(OrdnanceSpec, i32, EntityTeam, Vec3, Vec3, i32)> = Vec::new();
        let mut spotter_impacts: Vec<(i32, EntityTeam, Vec3, Vec3, i32, i32)> = Vec::new();
        let mut markers: Vec<(i32, i32, EntityTeam, Vec3, Vec3)> = Vec::new();
        let mut lost_satchels: Vec<i32> = Vec::new();
        let live = std::mem::take(&mut self.ordnance.live);
        let mut kept = Vec::with_capacity(live.len());
        for mut o in live {
            let kind = o.spec.kind;
            let mut remove = false;
            let custom_gravity = self.custom_projectile_gravity_for(o.entity_num);
            let step_dt = (level_time.saturating_sub(o.last_step_ms) as f32 * 0.001).max(0.0);
            let mut custom_vel_start = None;
            if let Some(g_scale) = custom_gravity
                && o.path.tr_type == TrajectoryType::Linear
                && step_dt > 0.0
            {
                let v0 = o.path.delta;
                custom_vel_start = Some((v0, g_scale));
                o.path.base = o.origin;
                o.path.time = o.last_step_ms;
                o.path.delta = v0
                    - Vec3::new(
                        0.0,
                        0.0,
                        0.5 * CUSTOM_PROJECTILE_GRAVITY * g_scale * step_dt,
                    );
            }
            let motion = ordnance::step_missile(&mut o, level_time, world, &bodies);
            if let Some((v0, g_scale)) = custom_vel_start
                && matches!(motion, Motion::Moving)
            {
                o.path.base = o.origin;
                o.path.time = level_time;
                o.path.delta =
                    v0 - Vec3::new(0.0, 0.0, CUSTOM_PROJECTILE_GRAVITY * g_scale * step_dt);
            }
            match motion {
                Motion::Impact {
                    pos,
                    normal,
                    hit_entity,
                } => {
                    if kind == OrdnanceKind::SpotterShell {
                        spotter_impacts.push((
                            o.owner,
                            o.team,
                            pos,
                            normal,
                            hit_entity,
                            o.spotter_expire_at_ms,
                        ));
                    } else {
                        detonations.push((o.spec, o.owner, o.team, pos, normal, hit_entity));
                    }
                    remove = true;
                }
                Motion::Lost => remove = true,
                Motion::Bounced { surface_flags, .. } | Motion::Stopped { surface_flags, .. } => {
                    // G_MissileImpact: `EV_GRENADE_BOUNCE` on every bounce (rate-limited so a
                    // body wedged in geometry cannot flood the event slots).
                    if level_time.saturating_sub(o.last_bounce_event_ms) >= BOUNCE_SOUND_COOLDOWN_MS
                    {
                        o.push_event(EV_GRENADE_BOUNCE, footstep_for_surface(surface_flags));
                        o.last_bounce_event_ms = level_time;
                    }
                }
                Motion::Moving => {}
            }
            if !remove
                && !o.path.is_moving()
                && kind.bounces()
                && ordnance::unsupported(world, o.origin, kind.bounds())
            {
                // Underlying vehicle or support moved away: fall again.
                o.path = Path::gravity(o.origin, Vec3::ZERO, level_time);
            }
            if !remove && o.in_sky && o.fuse_at_ms.is_some_and(|t| level_time >= t) {
                // A fuse running out above the skybox hurts nobody: drop it quietly.
                remove = true;
            }
            if !remove {
                let fuse_due = o.fuse_at_ms.is_some_and(|t| level_time >= t);
                match kind {
                    OrdnanceKind::SmokeMarker => {
                        if fuse_due && !o.strike_called {
                            o.strike_called = true;
                            markers.push((
                                o.entity_num,
                                o.owner,
                                o.team,
                                o.origin,
                                o.thrower_origin,
                            ));
                        } else if fuse_due {
                            // G_ExplodeMissile: the canister goes off once the strike is called
                            // or refused (140 / 140, MOD_SMOKEGRENADE).
                            detonations.push((
                                o.spec,
                                o.owner,
                                o.team,
                                o.origin,
                                Vec3::Z,
                                ENTITYNUM_WORLD,
                            ));
                            remove = true;
                        }
                    }
                    OrdnanceKind::SmokeBomb => {
                        if o.smoke_since_ms.is_none()
                            && (!o.path.is_moving()
                                || level_time.saturating_sub(o.spawned_ms) >= 1_500)
                        {
                            o.smoke_since_ms = Some(level_time);
                            o.expire_at_ms = level_time.saturating_add(20_000);
                        }
                    }
                    OrdnanceKind::Landmine => {
                        // Unarmed mines are inert (no fuse) until they expire.
                        if o.armed && !o.triggered {
                            // G_LandminePrime: live 2 s after arming, then G_LandmineThink
                            // -> LandMineTrigger (`effect1Time = 2`, `s.time` = trigger time).
                            let primed =
                                level_time >= o.armed_at_ms.saturating_add(LANDMINE_PRIME_DELAY_MS);
                            if primed && self.landmine_occupied(o.origin, o.team, o.owner, true) {
                                o.triggered = true;
                                o.triggered_at_ms = level_time;
                                o.fuse_at_ms = None;
                            }
                        } else if o.triggered && o.fuse_at_ms.is_none() {
                            // LandminePostThink -> LandMinePostTrigger: blows 300 ms after
                            // nobody is left on it (an engineer may still defuse it meanwhile).
                            if !self.landmine_occupied(o.origin, o.team, o.owner, false) {
                                o.fuse_at_ms =
                                    Some(level_time.saturating_add(LANDMINE_TRIGGER_DELAY_MS));
                            }
                        } else if fuse_due {
                            detonations.push((
                                o.spec,
                                o.owner,
                                o.team,
                                o.origin,
                                Vec3::Z,
                                ENTITYNUM_WORLD,
                            ));
                            remove = true;
                        }
                    }
                    OrdnanceKind::Spotter | OrdnanceKind::Satchel => {}
                    OrdnanceKind::SpotterShell => {
                        if fuse_due {
                            spotter_impacts.push((
                                o.owner,
                                o.team,
                                o.origin,
                                Vec3::Z,
                                ENTITYNUM_WORLD,
                                o.spotter_expire_at_ms,
                            ));
                            remove = true;
                        }
                    }
                    _ => {
                        if fuse_due {
                            detonations.push((
                                o.spec,
                                o.owner,
                                o.team,
                                o.origin,
                                Vec3::Z,
                                ENTITYNUM_WORLD,
                            ));
                            remove = true;
                        }
                    }
                }
            }
            if !remove && level_time >= o.expire_at_ms {
                remove = true;
            }
            if remove {
                if kind == OrdnanceKind::Satchel {
                    lost_satchels.push(o.owner);
                }
                self.remove_custom_projectile_gravity(o.entity_num);
                self.ordnance.pool.free(o.entity_num, level_time);
            } else {
                kept.push(o);
            }
        }
        kept.append(&mut self.ordnance.live);
        self.ordnance.live = kept;

        for (spec, owner, team, pos, normal, hit_entity) in detonations {
            self.detonate_with_hit(
                spec, owner, team, pos, normal, hit_entity, level_time, world,
            );
        }
        for (owner, team, pos, normal, hit_entity, spotter_expire_at_ms) in spotter_impacts {
            self.artillery_spotter_impact(
                owner,
                team,
                pos,
                normal,
                hit_entity,
                spotter_expire_at_ms,
                level_time,
                world,
            );
        }
        for owner in lost_satchels {
            self.reset_satchel_detonator(owner);
        }
        for (marker_ent, owner, team, marker, thrower) in markers {
            // weapon_checkAirStrike: with friendly fire off, the marker of a thrower who left for
            // the spectators fizzles harmlessly within 50 ms.
            let fizzles = self.players.get(&owner).is_none_or(|p| p.spectator);
            let explode_at_ms = if fizzles {
                level_time.saturating_add((self.crandom() * 50.0) as i32)
            } else {
                self.call_airstrike(owner, team, marker, thrower, level_time, world)
            };
            if let Some(m) = self
                .ordnance
                .live
                .iter_mut()
                .find(|o| o.entity_num == marker_ent)
            {
                if fizzles {
                    m.spec.splash_damage = 0;
                }
                m.fuse_at_ms = Some(explode_at_ms.max(level_time));
                m.expire_at_ms = explode_at_ms.max(level_time).saturating_add(1_000);
            }
        }
        self.run_packs(level_time, world);

        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.ordnance.strikes)
            .into_iter()
            .partition(|s| level_time >= s.at_ms);
        self.ordnance.strikes = waiting;
        for strike in due {
            match strike.kind {
                StrikeKind::AirstrikeBomb => {
                    self.detonate(
                        strike.spec,
                        strike.owner,
                        strike.team,
                        strike.origin,
                        Vec3::Z,
                        level_time,
                        world,
                    );
                }
                StrikeKind::ArtillerySpotter {
                    spotter_expire_at_ms,
                } => {
                    self.spawn_falling_arty_shell(
                        strike.spec,
                        strike.owner,
                        strike.team,
                        strike.origin,
                        spotter_expire_at_ms,
                        level_time,
                        world,
                    );
                }
                StrikeKind::ArtilleryShell => {
                    self.spawn_falling_arty_shell(
                        strike.spec,
                        strike.owner,
                        strike.team,
                        strike.origin,
                        0,
                        level_time,
                        world,
                    );
                }
            }
        }
    }

    pub(in crate::vehicles) fn reset_satchel_detonator(&mut self, owner: i32) {
        let Some(p) = self.players.get_mut(&owner) else {
            return;
        };
        let det = weapon_slot(weapon_entry(WP_SATCHEL_DET).clip_index);
        let satchel = weapon_slot(weapon_entry(WP_SATCHEL).clip_index);
        if p.pm_ps.ammoclip[det] == 0 {
            return;
        }
        p.pm_ps.ammoclip[det] = 0;
        p.pm_ps.ammoclip[satchel] = 1;
        p.wire_ps.ammoclip[det] = 0;
        p.wire_ps.ammoclip[satchel] = 1;
    }

    pub(in crate::vehicles) fn remove_owned_satchels(&mut self, client: i32, level_time: i32) {
        let pool = &mut self.ordnance.pool;
        self.ordnance.live.retain(|o| {
            let drop = o.owner == client && o.spec.kind == OrdnanceKind::Satchel;
            if drop {
                pool.free(o.entity_num, level_time);
            }
            !drop
        });
    }

    pub(in crate::vehicles) fn detonate_satchels(
        &mut self,
        client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let mut blown = Vec::new();
        let pool = &mut self.ordnance.pool;
        self.ordnance.live.retain(|o| {
            let blow = o.owner == client && o.spec.kind == OrdnanceKind::Satchel;
            if blow {
                pool.free(o.entity_num, level_time);
                blown.push((o.spec, o.team, o.origin));
            }
            !blow
        });
        // Always empty the detonator so it never gets stuck when no satchels remain.
        self.reset_satchel_detonator(client);
        for (spec, team, origin) in blown {
            self.detonate(spec, client, team, origin, Vec3::Z, level_time, world);
        }
    }

    /// `Weapon_Engineer` / `trap_EngineerTrace`: the dynamite, landmine or satchel whose resting
    /// box the eye trace of `engineer`'s pliers enters first within `CH_BREAKABLE_DIST`, with the
    /// engineer's team. Solid world, brushes and vehicles between the eye and the charge block
    /// it; players and bodies never do (`G_TempTraceIgnorePlayersAndBodies`).
    fn pliers_charge_target(
        &self,
        engineer: i32,
        world: &dyn CollisionWorld,
    ) -> Option<(usize, EntityTeam)> {
        let (eye, forward, team) = self
            .players
            .get(&engineer)
            .filter(|p| !p.spectator && p.health > 0 && p.seat.is_none())
            .map(|p| {
                let (forward, _, _) = angle_vectors(p.pm_ps.view_angles);
                (
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    forward.normalize_or_zero(),
                    p.team,
                )
            })?;
        if forward == Vec3::ZERO || !eye.is_finite() {
            return None;
        }
        let (idx, dist) = self
            .ordnance
            .live
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                // Weapon_Engineer: a triggered landmine can still be defused while someone
                // stands on it ("don't move, engineer!").
                (o.spec.kind == OrdnanceKind::Landmine
                    || o.spec.kind == OrdnanceKind::Satchel
                    || (o.spec.kind == OrdnanceKind::Dynamite && !o.triggered))
                    && !o.path.is_moving()
            })
            .filter_map(|(idx, o)| {
                let (mins, maxs) = if o.spec.kind == OrdnanceKind::Landmine {
                    (LANDMINE_TRACE_MINS, LANDMINE_TRACE_MAXS)
                } else {
                    (DYNAMITE_TRACE_MINS, DYNAMITE_TRACE_MAXS)
                };
                ray_aabb_distance(
                    eye,
                    forward,
                    o.origin + mins,
                    o.origin + maxs,
                    CH_BREAKABLE_DIST,
                )
                .map(|dist| (idx, dist))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        // Line of sight: stop just short of the box face so a charge lying on the floor or
        // against a wall is not blocked by the surface it rests on.
        let hit = eye + forward * (dist - 1.0).max(0.0);
        let tr = world.trace_world_and_entities(
            eye,
            hit,
            Vec3::ZERO,
            Vec3::ZERO,
            engineer,
            MASK_SOLID,
            false,
        );
        (!tr.start_solid && tr.fraction >= 1.0).then_some((idx, team))
    }

    /// `G_CheckForCursorHints` (`ET_MISSILE`): `HINT_DISARM` with the arm / defuse progress
    /// (`traceEnt->health`) so the client draws the progress bar for an engineer with pliers.
    pub(in crate::vehicles) fn ordnance_cursor_hint(
        &mut self,
        client_num: i32,
        world: &dyn CollisionWorld,
    ) {
        // g_main.c:G_CheckForCursorHints: a covert ops spotting a landmine sees `HINT_LANDMINE`
        // with the spotting progress for 500 ms after each spotting pass.
        let now = self.last_frame_time;
        let spotting = self
            .ordnance
            .mine_spot_hints
            .get(&client_num)
            .copied()
            .filter(|&(at_ms, _)| now.saturating_sub(at_ms) < LANDMINE_SPOT_INTERVAL_MS);
        if let Some((_, progress)) = spotting
            && let Some(p) = self.players.get_mut(&client_num)
            && p.player_class == PC_COVERTOPS
        {
            p.wire_ps.server_cursor_hint = HINT_LANDMINE;
            p.wire_ps.server_cursor_hint_val = progress;
            return;
        }
        let holds_pliers = self.players.get(&client_num).is_some_and(|p| {
            p.player_class == PC_ENGINEER && p.wire_ps.weapon == WP_PLIERS && p.seat.is_none()
        });
        if !holds_pliers {
            return;
        }
        let Some((idx, team)) = self.pliers_charge_target(client_num, world) else {
            return;
        };
        let o = &self.ordnance.live[idx];
        // Any engineer may defuse an armed charge or disarm a satchel; only the owning team
        // arms one.
        let actionable = o.armed || o.spec.kind == OrdnanceKind::Satchel || o.team == team;
        if !actionable {
            return;
        }
        let val = o.progress.clamp(0, 255);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.server_cursor_hint = HINT_DISARM;
            p.wire_ps.server_cursor_hint_val = val;
        }
    }

    /// `Weapon_Engineer` on a charge, once per pliers fire event: `G_ArmDynamite` /
    /// `G_ArmLandmine` for the owning team only, `G_DisarmDynamite` / `G_DisarmLandmine` for any
    /// engineer (own team included) once the 1 s post-arm grace has passed, and
    /// `G_DisarmSatchel` for any engineer.
    pub(in crate::vehicles) fn pliers_charge_work(
        &mut self,
        engineer: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let target = self.pliers_charge_target(engineer, world);
        let Some((idx, team)) = target else {
            return;
        };
        if self.ordnance.live[idx].spec.kind == OrdnanceKind::Satchel {
            self.pliers_disarm_satchel(engineer, idx, level_time);
            return;
        }
        // Map objectives (S2): no dynamite at friendly objectives; announce planted / defused
        // with the `PM_DYNAMITE` popup (`G_DynamitePlantedAnnoucement` / `G_DisarmDynamite`), or
        // a centre-print for objectives without a `CS_OID_TRIGGERS` slot.
        let (charge_pos, charge_kind, charge_armed, charge_team) = {
            let o = &self.ordnance.live[idx];
            (o.origin, o.spec.kind, o.armed, o.team)
        };
        let mut objective_note: Option<String> = None;
        let mut objective_popup: Option<(i32, i32)> = None;
        if charge_kind == OrdnanceKind::Dynamite {
            if !charge_armed && charge_team == team {
                match self.objectives_arm_check(team, charge_pos) {
                    Err(msg) => {
                        self.ordnance.notify(engineer, msg);
                        return;
                    }
                    Ok(Some(name)) => {
                        objective_popup = self
                            .dynamite_objective_oid(team, charge_pos, true)
                            .map(|oid| (DYNAMITE_PLANTED, oid));
                        if objective_popup.is_none() {
                            objective_note = Some(format!(
                                "cp \"{} dynamite planted at the {name}!\"",
                                crate::objectives::team_label(team)
                            ));
                        }
                    }
                    Ok(None) => {}
                }
            } else if charge_armed && charge_team != team {
                objective_popup = self
                    .dynamite_objective_oid(team, charge_pos, false)
                    .map(|oid| (DYNAMITE_DEFUSED, oid));
                if objective_popup.is_none() {
                    objective_note = self
                        .objective_name_near(charge_pos)
                        .map(|name| format!("cp \"Dynamite defused at the {name}!\""));
                }
            }
        }
        let o = &mut self.ordnance.live[idx];
        let name = if o.spec.kind == OrdnanceKind::Dynamite {
            "Dynamite"
        } else {
            "Landmine"
        };
        if !o.armed {
            if o.team != team {
                return;
            }
            o.progress += if o.spec.kind == OrdnanceKind::Dynamite {
                ARM_PROGRESS_PER_HIT
            } else {
                LANDMINE_ARM_PROGRESS_PER_HIT
            };
            if o.progress < 250 {
                return;
            }
            o.armed = true;
            o.armed_at_ms = level_time;
            // Prevents the arming engineer from immediately starting a defuse.
            o.progress = 5;
            if o.spec.kind == OrdnanceKind::Dynamite {
                o.fuse_at_ms = Some(level_time.saturating_add(DYNAMITE_FUSE_MS));
                o.expire_at_ms = level_time.saturating_add(DYNAMITE_FUSE_MS + 1_000);
            } else {
                o.expire_at_ms = level_time.saturating_add(600_000);
            }
            self.ordnance
                .notify(engineer, format!("cp \"{name} armed!\""));
            if let Some((action, oid)) = objective_popup {
                self.dynamite_popup(action, oid, team, level_time);
            } else if let Some(note) = objective_note.take() {
                self.ordnance.notify(-1, note);
            }
            if name == "Dynamite" {
                let msg = "cpm \"Dynamite planted: 30 seconds to detonation!\"".to_owned();
                let mates: Vec<i32> = self
                    .players
                    .iter()
                    .filter(|(_, p)| !p.spectator && p.team == team)
                    .map(|(&c, _)| c)
                    .collect();
                for mate in mates {
                    self.ordnance.notify(mate, msg.clone());
                }
                self.add_skill_points(
                    engineer,
                    SK_EXPLOSIVES_AND_CONSTRUCTION,
                    3.0,
                    "planting dynamite",
                );
            } else {
                self.add_skill_points(
                    engineer,
                    SK_EXPLOSIVES_AND_CONSTRUCTION,
                    1.0,
                    "arming a landmine",
                );
            }
        } else if level_time >= o.armed_at_ms.saturating_add(1_000) {
            // No team check: a team may lift its own mines or defuse its own dynamite.
            o.progress += DEFUSE_PROGRESS_PER_HIT;
            let done = if o.spec.kind == OrdnanceKind::Dynamite {
                DYNAMITE_DEFUSE_COMPLETED
            } else {
                LANDMINE_DEFUSE_COMPLETED
            };
            if o.progress < done {
                return;
            }
            let removed = self.ordnance.live.remove(idx);
            self.ordnance.pool.free(removed.entity_num, level_time);
            if removed.spec.kind == OrdnanceKind::Landmine {
                self.refund_landmine(engineer);
            }
            self.ordnance
                .notify(engineer, format!("cp \"{name} defused!\""));
            if removed.team != team {
                let (xp, reason) = if removed.spec.kind == OrdnanceKind::Dynamite {
                    (5.0, "defusing dynamite")
                } else {
                    (3.0, "disarming a landmine")
                };
                self.add_skill_points(engineer, SK_EXPLOSIVES_AND_CONSTRUCTION, xp, reason);
            }
            if let Some((action, oid)) = objective_popup {
                self.dynamite_popup(action, oid, team, level_time);
            } else if let Some(note) = objective_note.take() {
                self.ordnance.notify(-1, note);
            }
        }
    }

    /// `G_DisarmSatchel`: +3 per pliers hit from any engineer; at 250 the satchel is removed and
    /// `G_FreeSatchel` gives its owner the satchel back in place of the detonator.
    fn pliers_disarm_satchel(&mut self, engineer: i32, idx: usize, level_time: i32) {
        let Some(o) = self.ordnance.live.get_mut(idx) else {
            return;
        };
        o.progress += SATCHEL_DISARM_PROGRESS_PER_HIT;
        if o.progress < SATCHEL_DISARM_COMPLETED {
            return;
        }
        let removed = self.ordnance.live.remove(idx);
        self.ordnance.pool.free(removed.entity_num, level_time);
        self.reset_satchel_detonator(removed.owner);
        self.ordnance
            .notify(engineer, "cp \"Satchel charge disarmed\"".to_owned());
        if self
            .players
            .get(&engineer)
            .is_some_and(|p| p.team != removed.team)
        {
            self.add_skill_points(
                engineer,
                SK_EXPLOSIVES_AND_CONSTRUCTION,
                3.0,
                "disarming a satchel",
            );
        }
    }

    /// `G_DisarmLandmine` -> `Add_Ammo(ent, WP_LANDMINE, 1, qfalse)`: one landmine back into
    /// `ps.ammo`, capped at `BG_MaxAmmoForWeapon` less the clip (landmines use no clip).
    fn refund_landmine(&mut self, engineer: i32) {
        let Some(p) = self.players.get_mut(&engineer) else {
            return;
        };
        let wd = weapon_entry(WP_LANDMINE);
        let ammo = weapon_slot(wd.ammo_index);
        let clip = weapon_slot(wd.clip_index);
        let mut max_ammo = wd.max_ammo;
        if !wd.use_clip {
            max_ammo -= p.pm_ps.ammoclip[clip];
        }
        p.pm_ps.ammo[ammo] = p.pm_ps.ammo[ammo].saturating_add(1).min(max_ammo).max(0);
        sync_pmove_weapon_state(&p.pm_ps, &mut p.wire_ps, p.health);
    }

    /// g_missile.c:G_LandmineSnapshotCallback for ordnance entity `entity_num`: `Some(reveal_to)`
    /// when it is an armed, untriggered, unspotted landmine the enemy team must not receive,
    /// listing the enemy covert ops zoomed in with binoculars, who still get it. Own team and
    /// spectators always receive it. PVS is left to the interest engine; Battle Sense and
    /// shoutcasters are not ported.
    pub(in crate::vehicles) fn landmine_enemy_reveal(&self, entity_num: i32) -> Option<Vec<i32>> {
        let mine = self
            .ordnance
            .live
            .iter()
            .find(|o| o.entity_num == entity_num && o.landmine_hidden_from_enemies())?;
        let mut reveal: Vec<i32> = self
            .players
            .iter()
            .filter(|(_, p)| {
                !p.spectator
                    && p.team.is_enemy_of(mine.team)
                    && p.player_class == PC_COVERTOPS
                    && p.pm_ps.eflags.contains(EntityFlags::ZOOMING)
            })
            .map(|(&client, _)| client)
            .collect();
        reveal.sort_unstable();
        Some(reveal)
    }

    /// Ordnance, packs, planes and temp events as `(state, team, single client, broadcast)`.
    pub(in crate::vehicles) fn ordnance_entities(
        &self,
    ) -> Vec<(EntityState, EntityTeam, Option<i32>, bool)> {
        let now = self.last_frame_time;
        let mut out = Vec::with_capacity(
            self.ordnance.live.len()
                + self.ordnance.packs.len()
                + self.ordnance.planes.len()
                + self.ordnance.temp_events.len(),
        );
        for o in &self.ordnance.live {
            out.push((
                o.entity_state(i32::from(o.team.wire_id()), now),
                o.team,
                None,
                false,
            ));
        }
        for pack in &self.ordnance.packs {
            let team = self
                .players
                .get(&pack.owner)
                .map_or(EntityTeam::Neutral, |p| p.team);
            out.push((pack.entity_state(), team, None, false));
        }
        // Weapons dropped by players entering limbo (`TossWeapons`, #187).
        for drop in &self.ordnance.weapon_drops {
            out.push((drop.entity_state(), EntityTeam::Neutral, None, false));
        }
        for plane in &self.ordnance.planes {
            if now >= plane.spawn_ms {
                out.push((
                    plane.entity_state(i32::from(plane.team.wire_id()), now),
                    plane.team,
                    None,
                    false,
                ));
            }
        }
        for t in &self.ordnance.temp_events {
            out.push((t.state, EntityTeam::Neutral, t.single_client, t.broadcast));
        }
        out
    }

    /// Liquid hazard check respecting [`VehicleClass::can_float`]: watercraft and amphibious
    /// vehicles survive `CONTENTS_WATER` and are only destroyed by lava or slime, while land
    /// vehicles drown normally (#203).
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

    fn custom_projectile_gravity_for(&self, ordnance_ent: i32) -> Option<f32> {
        self.vehicles.iter().find_map(|v| {
            v.custom_projectile_gravity
                .iter()
                .find(|&&(e, _)| e == ordnance_ent)
                .map(|&(_, g)| g)
        })
    }

    fn remove_custom_projectile_gravity(&mut self, ordnance_ent: i32) {
        for v in &mut self.vehicles {
            v.custom_projectile_gravity
                .retain(|&(e, _)| e != ordnance_ent);
        }
    }

    /// Fire a custom or extended data-driven vehicle weapon bound to `seat_index` (#203).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn fire_custom_vehicle_weapon(
        &mut self,
        vehicle_idx: usize,
        seat_index: u8,
        shooter_client: i32,
        aim_angles: Vec3,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(spec) = self.vehicles.get(vehicle_idx).map(|v| Arc::clone(&v.spec)) else {
            return;
        };
        if self.vehicles[vehicle_idx].dormant || self.vehicles[vehicle_idx].is_destroyed() {
            return;
        }
        let Some(weapon) = spec.seat_weapon(seat_index) else {
            return;
        };

        let slot_idx = ensure_custom_weapon_slot(
            &mut self.vehicles[vehicle_idx].custom_weapon_states,
            &weapon,
            level_time,
        );
        {
            let st = &mut self.vehicles[vehicle_idx].custom_weapon_states[slot_idx];
            if st.overheated || level_time < st.next_fire_time || st.burst_remaining > 0 {
                return;
            }
            if weapon.clip_size > 0 && st.clip_remaining == 0 {
                st.clip_remaining = weapon.clip_size;
            }
        }

        let shot_seed = {
            let st = &mut self.vehicles[vehicle_idx].custom_weapon_states[slot_idx];
            st.shot_counter = st.shot_counter.wrapping_add(1);
            st.shot_counter
        };
        if !self.fire_custom_vehicle_weapon_round(
            vehicle_idx,
            seat_index,
            shooter_client,
            aim_angles,
            &weapon,
            shot_seed,
            level_time,
            world,
        ) {
            return;
        }

        let v = &mut self.vehicles[vehicle_idx];
        let st = &mut v.custom_weapon_states[slot_idx];
        if weapon.clip_size > 0 {
            st.clip_remaining = st.clip_remaining.saturating_sub(1);
        }
        if weapon.heat_per_shot > 0 {
            st.heat = (st.heat + f32::from(weapon.heat_per_shot)).min(255.0);
            if st.heat >= 255.0 {
                st.overheated = true;
            }
        }
        let follow_ups = if weapon.burst_count > 1 {
            let wanted = weapon.burst_count - 1;
            if weapon.clip_size > 0 {
                wanted.min(st.clip_remaining.min(u16::from(u8::MAX)) as u8)
            } else {
                wanted
            }
        } else {
            0
        };
        if follow_ups > 0 {
            st.burst_remaining = follow_ups;
            st.burst_next_time = level_time.saturating_add(weapon.burst_interval_ms);
            st.burst_shooter = shooter_client;
            st.burst_seat_index = seat_index;
            st.burst_aim_angles = aim_angles;
            let burst_span = weapon
                .burst_interval_ms
                .saturating_mul(i32::from(follow_ups));
            st.next_fire_time = level_time.saturating_add(weapon.fire_interval_ms.max(burst_span));
        } else if weapon.clip_size > 0 && st.clip_remaining == 0 {
            let reload = weapon.reload_ms.max(weapon.fire_interval_ms);
            st.next_fire_time = level_time.saturating_add(reload);
        } else {
            st.next_fire_time = level_time.saturating_add(weapon.fire_interval_ms);
        }
        if seat_index == 0 {
            v.cannon_ready_time = st.next_fire_time;
        }
    }

    /// Advance pending multi-round bursts and cool heat for custom vehicle weapons (#203).
    pub(in crate::vehicles) fn tick_custom_vehicle_weapons(
        &mut self,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let mut due_shots: Vec<(usize, usize, u8, i32, Vec3, DynamicVehicleWeaponSpec, u32)> =
            Vec::new();

        for v_idx in 0..self.vehicles.len() {
            let dt_ms = level_time
                .saturating_sub(self.vehicles[v_idx].last_custom_weapon_tick_ms)
                .max(0);
            self.vehicles[v_idx].last_custom_weapon_tick_ms = level_time;
            let dt_secs = dt_ms as f32 * 0.001;
            if self.vehicles[v_idx].dormant || self.vehicles[v_idx].is_destroyed() {
                for st in &mut self.vehicles[v_idx].custom_weapon_states {
                    st.burst_remaining = 0;
                }
                continue;
            }
            let spec = Arc::clone(&self.vehicles[v_idx].spec);
            for slot_idx in 0..self.vehicles[v_idx].custom_weapon_states.len() {
                let slot_name = self.vehicles[v_idx].custom_weapon_states[slot_idx]
                    .slot
                    .clone();
                let Some(weapon) = spec.weapon_for_slot(&slot_name) else {
                    continue;
                };
                let (occupants, custom_states) = {
                    let v = &mut self.vehicles[v_idx];
                    (&v.occupants, &mut v.custom_weapon_states)
                };
                let st = &mut custom_states[slot_idx];
                if dt_secs > 0.0 && weapon.cool_per_sec > 0.0 && st.heat > 0.0 {
                    st.heat = (st.heat - weapon.cool_per_sec * dt_secs).max(0.0);
                    if st.overheated && st.heat <= 128.0 {
                        st.overheated = false;
                    }
                }
                if st.burst_remaining > 0 && level_time >= st.burst_next_time {
                    let seat_idx = st.burst_seat_index;
                    let shooter = st.burst_shooter;
                    let still_seated =
                        occupants.get(usize::from(seat_idx)).copied().flatten() == Some(shooter);
                    if !still_seated || st.overheated {
                        st.burst_remaining = 0;
                        continue;
                    }
                    st.shot_counter = st.shot_counter.wrapping_add(1);
                    let seed = st.shot_counter;
                    let aim = self
                        .players
                        .get(&shooter)
                        .map_or(st.burst_aim_angles, |p| p.last_aim_angles);
                    due_shots.push((v_idx, slot_idx, seat_idx, shooter, aim, weapon, seed));
                }
            }
        }

        for (v_idx, slot_idx, seat_idx, shooter, aim, weapon, seed) in due_shots {
            let fired = self.fire_custom_vehicle_weapon_round(
                v_idx, seat_idx, shooter, aim, &weapon, seed, level_time, world,
            );
            let v = &mut self.vehicles[v_idx];
            if let Some(st) = v.custom_weapon_states.get_mut(slot_idx) {
                st.burst_remaining = st.burst_remaining.saturating_sub(1);
                if fired {
                    if weapon.clip_size > 0 {
                        st.clip_remaining = st.clip_remaining.saturating_sub(1);
                    }
                    if weapon.heat_per_shot > 0 {
                        st.heat = (st.heat + f32::from(weapon.heat_per_shot)).min(255.0);
                        if st.heat >= 255.0 {
                            st.overheated = true;
                            st.burst_remaining = 0;
                        }
                    }
                }
                if st.burst_remaining > 0 {
                    st.burst_next_time = level_time.saturating_add(weapon.burst_interval_ms);
                } else if weapon.clip_size > 0 && st.clip_remaining == 0 {
                    let reload = weapon.reload_ms.max(weapon.fire_interval_ms);
                    st.next_fire_time = st.next_fire_time.max(level_time.saturating_add(reload));
                    if seat_idx == 0 {
                        v.cannon_ready_time = st.next_fire_time;
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fire_custom_vehicle_weapon_round(
        &mut self,
        vehicle_idx: usize,
        seat_index: u8,
        shooter_client: i32,
        aim_angles: Vec3,
        weapon: &DynamicVehicleWeaponSpec,
        shot_counter: u32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let spec = Arc::clone(&self.vehicles[vehicle_idx].spec);
        let Some((muzzle, base_dir)) = vehicle_seat_weapon_muzzle_with_spec(
            &self.vehicles[vehicle_idx].move_state,
            &spec,
            seat_index,
            aim_angles,
        ) else {
            return false;
        };
        let vehicle_ent = self.vehicles[vehicle_idx].entity_num;
        let seed = ((level_time as u64) << 32)
            ^ ((vehicle_ent as u64) << 16)
            ^ ((u64::from(seat_index)) << 8)
            ^ u64::from(shot_counter);
        let dir = apply_deterministic_weapon_spread(base_dir, weapon.spread_deg, seed);
        if !muzzle.is_finite() || !dir.is_finite() || dir.length_squared() < 1e-4 {
            return false;
        }

        if seat_index == 0 || weapon.slot == "main_cannon" {
            self.vehicles[vehicle_idx].cannon_fire_pending = true;
            self.sound_events.push(VehicleSoundEvent {
                vehicle_entity_num: vehicle_ent,
                kind: VehicleSoundKind::MainCannonFire,
                origin: muzzle,
                server_time_ms: level_time,
            });
        } else {
            self.vehicles[vehicle_idx].mg_fire_pending = true;
            self.sound_events.push(VehicleSoundEvent {
                vehicle_entity_num: vehicle_ent,
                kind: VehicleSoundKind::TopMgFire,
                origin: muzzle,
                server_time_ms: level_time,
            });
        }

        match weapon.fire_mode {
            VehicleWeaponFireMode::Hitscan => {
                self.apply_hitscan_ray(
                    shooter_client,
                    vehicle_ent,
                    muzzle,
                    dir,
                    weapon.damage,
                    level_time,
                    world,
                );
                if weapon.splash_radius > 0.0 && weapon.splash_damage > 0 {
                    let end = muzzle + dir * VEHICLE_WEAPON_MAX_RANGE;
                    let tr = world.trace_world_and_entities(
                        muzzle,
                        end,
                        Vec3::ZERO,
                        Vec3::ZERO,
                        vehicle_ent,
                        MASK_SHOT,
                        false,
                    );
                    if tr.fraction < 1.0 && tr.end_pos.is_finite() {
                        let shooter_team = self
                            .players
                            .get(&shooter_client)
                            .map_or(EntityTeam::Neutral, |p| p.team);
                        let normal = tr.plane_normal.normalize_or(Vec3::Z);
                        self.radius_damage(
                            Blast {
                                origin: tr.end_pos + normal * 2.0,
                                attacker: shooter_client,
                                attacker_team: shooter_team,
                                damage: weapon.splash_damage as f32,
                                radius: weapon.splash_radius,
                                cause: DamageCause::new(mod_::MOD_EXPLOSIVE, WP_PANZERFAUST),
                                direct_vehicle: None,
                                tank_splash_scale: 1.0,
                                ignore: None,
                            },
                            level_time,
                            world,
                        );
                    }
                }
                true
            }
            VehicleWeaponFireMode::Projectile => {
                let shooter_team = self
                    .players
                    .get(&shooter_client)
                    .map_or(EntityTeam::Neutral, |p| p.team);
                let is_mortar = weapon
                    .weapon_ref
                    .as_deref()
                    .is_some_and(|r| r.to_ascii_lowercase().contains("mortar"));
                let (wire_weapon, mod_id) = if is_mortar {
                    (WP_MORTAR_SET, mod_::MOD_MORTAR)
                } else {
                    (WP_PANZERFAUST, mod_::MOD_EXPLOSIVE)
                };
                let (splash_damage, splash_radius) = if weapon.splash_radius > 0.0 {
                    (weapon.splash_damage.max(1), weapon.splash_radius)
                } else {
                    (weapon.damage.max(1), 1.0)
                };
                let shell_spec = OrdnanceSpec {
                    kind: OrdnanceKind::TankShell,
                    weapon: wire_weapon,
                    splash_damage,
                    splash_radius,
                    means_of_death: mod_id,
                };

                let clear_end = muzzle + dir * 16.0;
                let clear_tr = world.trace_world_and_entities(
                    muzzle,
                    clear_end,
                    Vec3::ZERO,
                    Vec3::ZERO,
                    vehicle_ent,
                    ordnance::MASK_MISSILESHOT,
                    false,
                );
                if clear_tr.start_solid || clear_tr.all_solid || clear_tr.fraction < 1.0 {
                    let normal = if clear_tr.plane_normal.length_squared() > 1e-4 {
                        clear_tr.plane_normal
                    } else {
                        -dir
                    };
                    self.detonate_with_hit(
                        shell_spec,
                        shooter_client,
                        shooter_team,
                        clear_tr.end_pos,
                        normal,
                        clear_tr.entity_num,
                        level_time,
                        world,
                    );
                    return true;
                }

                let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
                    tracing::warn!(
                        shooter_client,
                        vehicle_ent,
                        slot = %weapon.slot,
                        "ordnance entity pool exhausted; custom vehicle projectile discarded"
                    );
                    return false;
                };
                let mut delta = dir * weapon.projectile_speed.max(100.0);
                snap_vector(&mut delta);
                let g_scale = weapon.gravity_scale.clamp(0.0, 4.0);
                let path = if g_scale <= 1e-4 {
                    Path::linear(muzzle, delta, level_time)
                } else if (g_scale - 1.0).abs() <= 1e-4 {
                    Path::gravity(muzzle, delta, level_time)
                } else {
                    self.vehicles[vehicle_idx]
                        .custom_projectile_gravity
                        .push((entity_num, g_scale));
                    Path::linear(muzzle, delta, level_time)
                };
                let launch = Launch {
                    start: muzzle,
                    path,
                };
                let mut shell = LiveOrdnance::new(
                    entity_num,
                    shell_spec,
                    shooter_client,
                    shooter_team,
                    launch,
                    level_time,
                );
                shell.pass_entity = vehicle_ent;
                shell.fuse_at_ms = Some(level_time.saturating_add(12_000));
                shell.expire_at_ms = level_time.saturating_add(13_000);
                self.ordnance.live.push(shell);
                true
            }
        }
    }
}

fn ensure_custom_weapon_slot(
    states: &mut Vec<VehicleWeaponSlotState>,
    weapon: &DynamicVehicleWeaponSpec,
    level_time: i32,
) -> usize {
    if let Some(idx) = states.iter().position(|s| s.slot == weapon.slot) {
        return idx;
    }
    states.push(VehicleWeaponSlotState::new(
        weapon.slot.clone(),
        weapon.clip_size,
        level_time,
    ));
    states.len() - 1
}

fn apply_deterministic_weapon_spread(dir: Vec3, spread_deg: f32, seed: u64) -> Vec3 {
    let dir = dir.normalize_or_zero();
    if !spread_deg.is_finite() || spread_deg <= 1e-4 || dir.length_squared() < 1e-4 {
        return dir;
    }
    let up_ref = if dir.z.abs() < 0.95 { Vec3::Z } else { Vec3::X };
    let right = dir.cross(up_ref).normalize_or(Vec3::Y);
    let up = right.cross(dir).normalize_or(Vec3::Z);
    let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    let u = (((z & 0xFFFF) as f32) / 32_767.5) - 1.0;
    let v = ((((z >> 16) & 0xFFFF) as f32) / 32_767.5) - 1.0;
    let tan_spread = spread_deg.clamp(0.0, 30.0).to_radians().tan();
    (dir + right * (u * tan_spread) + up * (v * tan_spread)).normalize_or(dir)
}
