use etgold_net::EntityState;
use etgold_physics::bg_classes::{WP_SATCHEL, WP_SATCHEL_DET};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_SOLID, STAND_MAXS, STAND_MINS,
    VehicleDefId, angle_vectors, footstep_for_surface, weapon_entry,
};
use glam::Vec3;

use super::super::ordnance::{
    self, ARMORED_HULL_EXPLOSIVE_SCALE, EV_GRENADE_BOUNCE, EV_MISSILE_MISS, EV_MISSILE_MISS_SMALL,
    LiveOrdnance, MAX_LANDMINES_PER_TEAM, MAX_ORDNANCE_PER_CLIENT, Motion, OrdnanceKind,
    OrdnanceSpec, Path, PlayerBody, StrikeKind, dir_to_byte, means_of_death as mod_,
    temp_event_state,
};
use super::super::player::{PC_ENGINEER, WP_PLIERS};
use super::super::{NativeVehicleGameHost, ServerVehicle, hull_closest_point, weapon_slot};
use super::damage::{DamageCause, GIB_HEALTH};
use crate::game_abi::HostCombatEvent;
use crate::interest::EntityTeam;

const PLIERS_CHARGE_RANGE: f32 = 80.0;
/// `HINT_DISARM` (`hintType_t` = 39): engineer pliers on a charge, with arm/defuse progress.
const HINT_DISARM: i32 = 39;
const PLIERS_CHARGE_RADIUS: f32 = 24.0;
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
const LANDMINE_TRIGGER_DELAY_MS: i32 = 300;
const MIN_BOUNCE_SOUND_SPEED: f32 = 80.0;
const BOUNCE_SOUND_COOLDOWN_MS: i32 = 160;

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
    if v.def_id == VehicleDefId::TANK {
        return if is_direct {
            1.0
        } else {
            blast.tank_splash_scale
        };
    }
    if v.def_id == VehicleDefId::TRANSPORT_TRUCK {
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

        let mut player_hits: Vec<(i32, i32)> = Vec::new();
        for (&cid, p) in &self.players {
            // Wounded bodies still take splash (`player_die` leaves `takedamage` set) and are
            // gibbed past `GIB_HEALTH`; gibbed bodies are gone.
            if p.spectator || p.health <= GIB_HEALTH {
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
                player_hits.push((cid, dmg));
            }
        }

        let mut vehicle_hits: Vec<(i32, i32)> = Vec::new();
        for (idx, v) in self.vehicles.iter().enumerate() {
            if v.is_destroyed() || self.is_friendly_vehicle(idx, blast.attacker_team) {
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
        player_hits.sort_unstable();
        let attacker_is_client = self.players.contains_key(&blast.attacker);
        let mut hit_enemy = false;
        for (cid, dmg) in player_hits {
            let dealt = self.damage_player(
                cid,
                blast.attacker,
                dmg,
                blast.cause,
                Some(blast.origin),
                level_time,
                world,
            );
            if attacker_is_client && cid != blast.attacker && dealt > 0 {
                hit_enemy = true;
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
        let mut es = temp_event_state(0, origin, EV_MISSILE_MISS, dir_to_byte(normal));
        es.weapon = spec.weapon;
        es.client_num = owner;
        if self.ordnance.spawn_temp_event(es, level_time).is_none() {
            tracing::debug!(
                weapon = spec.weapon,
                "no free entity slot for an explosion event"
            );
        }
        self.pending_territory_events.push(format!(
            "explosion:{owner}:{:.2}:{:.2}:{:.2}:{:.1}:{}",
            origin.x, origin.y, origin.z, spec.splash_radius, spec.splash_damage
        ));
        // Dynamite (and satchels where allowed) destroy enemy map objectives in reach (S2).
        self.objectives_blast(spec.kind, team, origin);
        let is_tank_shell = spec.kind == OrdnanceKind::TankShell;
        let direct_vehicle =
            (is_tank_shell && self.vehicle_index(hit_entity).is_some()).then_some(hit_entity);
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
            },
            level_time,
            world,
        );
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
            OrdnanceKind::Rocket => (Some(10_000), 11_000),
            OrdnanceKind::MortarShell => (Some(15_000), 16_000),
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

    /// True when `p`'s feet are inside the trigger box of the mine at `mine`.
    fn standing_on_landmine(p: &super::super::player::NativePlayer, mine: Vec3) -> bool {
        if p.spectator || p.health <= 0 || p.seat.is_some() {
            return false;
        }
        let feet = p.wire_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.mins.z.min(0.0));
        (feet.x - mine.x).abs() <= 24.0
            && (feet.y - mine.y).abs() <= 24.0
            && feet.z >= mine.z - 16.0
            && feet.z <= mine.z + 32.0
    }

    fn landmine_stepped_on(&self, mine: Vec3, team: EntityTeam) -> bool {
        let enemy_player = self
            .players
            .values()
            .any(|p| p.team != team && Self::standing_on_landmine(p, mine));
        if enemy_player {
            return true;
        }
        self.vehicles.iter().enumerate().any(|(idx, v)| {
            !v.is_destroyed()
                && !self.is_friendly_vehicle(idx, team)
                && v.has_any_occupant()
                && hull_closest_point(v, mine).is_some_and(|c| c.distance(mine) <= 16.0)
        })
    }

    /// Per-frame ordnance upkeep: temp events, projectiles, charges, packs and queued strikes.
    pub(in crate::vehicles) fn run_ordnance(
        &mut self,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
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

        let bodies = self.player_bodies();
        let mut detonations: Vec<(OrdnanceSpec, i32, EntityTeam, Vec3, Vec3, i32)> = Vec::new();
        let mut spotter_impacts: Vec<(i32, EntityTeam, Vec3, Vec3, i32)> = Vec::new();
        let mut markers: Vec<(i32, i32, EntityTeam, Vec3, Vec3)> = Vec::new();
        let mut lost_satchels: Vec<i32> = Vec::new();
        let live = std::mem::take(&mut self.ordnance.live);
        let mut kept = Vec::with_capacity(live.len());
        for mut o in live {
            let kind = o.spec.kind;
            let mut remove = false;
            let motion = ordnance::step_body(
                &mut o.path,
                &mut o.origin,
                &mut o.last_step_ms,
                level_time,
                kind.bounds(),
                kind.bounce(),
                world,
                &bodies,
                o.owner,
                o.pass_entity,
            );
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
                            o.spotter_expire_at_ms,
                        ));
                    } else {
                        detonations.push((o.spec, o.owner, o.team, pos, normal, hit_entity));
                    }
                    remove = true;
                }
                Motion::Lost => remove = true,
                Motion::Bounced {
                    surface_flags,
                    impact_speed,
                }
                | Motion::Stopped {
                    surface_flags,
                    impact_speed,
                } => {
                    if impact_speed >= MIN_BOUNCE_SOUND_SPEED
                        && level_time.saturating_sub(o.last_bounce_event_ms)
                            >= BOUNCE_SOUND_COOLDOWN_MS
                    {
                        o.push_event(EV_GRENADE_BOUNCE, footstep_for_surface(surface_flags));
                        o.last_bounce_event_ms = level_time;
                    }
                }
                Motion::Moving => {}
            }
            if !remove
                && !o.path.is_moving()
                && kind.bounce().is_some()
                && ordnance::unsupported(world, o.origin, kind.bounds())
            {
                // Underlying vehicle or support moved away: fall again.
                o.path = Path::gravity(o.origin, Vec3::ZERO, level_time);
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
                        // `G_LandmineThink`: the planter sets off their own mine too (teammates
                        // never do; native servers run without friendly fire).
                        let owner_on = o.armed
                            && self
                                .players
                                .get(&o.owner)
                                .is_some_and(|p| Self::standing_on_landmine(p, o.origin));
                        if o.armed && !owner_on {
                            o.owner_clear = true;
                        }
                        if o.armed
                            && !o.triggered
                            && ((owner_on && o.owner_clear)
                                || self.landmine_stepped_on(o.origin, o.team))
                        {
                            o.triggered = true;
                            o.fuse_at_ms =
                                Some(level_time.saturating_add(LANDMINE_TRIGGER_DELAY_MS));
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
        for (owner, team, pos, normal, spotter_expire_at_ms) in spotter_impacts {
            let n = if normal.is_finite() && normal.length_squared() > 1e-6 {
                normal.normalize()
            } else {
                Vec3::Z
            };
            let hit = pos + n * 2.0;
            let mut puff = temp_event_state(0, hit, EV_MISSILE_MISS_SMALL, dir_to_byte(n));
            puff.weapon = ordnance::WP_ARTY;
            puff.client_num = owner;
            let _ = self.ordnance.spawn_temp_event(puff, level_time);
            self.spawn_artillery_spotter_smoke(owner, team, hit, spotter_expire_at_ms, level_time);
        }
        for owner in lost_satchels {
            self.reset_satchel_detonator(owner);
        }
        for (marker_ent, owner, team, marker, thrower) in markers {
            let called = self.call_airstrike(owner, team, marker, thrower, level_time, world);
            if let Some(m) = self
                .ordnance
                .live
                .iter_mut()
                .find(|o| o.entity_num == marker_ent)
            {
                m.expire_at_ms = match called {
                    Some(last_bomb_ms) => last_bomb_ms.saturating_add(1_500),
                    None => level_time.saturating_add(400),
                };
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

    /// Dynamite / landmine under `engineer`'s pliers (closest along the view ray), with their team.
    fn pliers_charge_target(&self, engineer: i32) -> Option<(usize, EntityTeam)> {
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
        let end = eye + forward * PLIERS_CHARGE_RANGE;
        self.ordnance
            .live
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                matches!(o.spec.kind, OrdnanceKind::Dynamite | OrdnanceKind::Landmine)
                    && !o.path.is_moving()
                    && !o.triggered
            })
            .filter_map(|(idx, o)| {
                let (t, dist) = segment_distance(eye, end, o.origin + Vec3::new(0.0, 0.0, 4.0));
                (dist <= PLIERS_CHARGE_RADIUS).then_some((idx, t))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(idx, _)| (idx, team))
    }

    /// `G_CheckForCursorHints` (`ET_MISSILE`): `HINT_DISARM` with the arm / defuse progress
    /// (`traceEnt->health`) so the client draws the progress bar for an engineer with pliers.
    pub(in crate::vehicles) fn ordnance_cursor_hint(&mut self, client_num: i32) {
        let holds_pliers = self.players.get(&client_num).is_some_and(|p| {
            p.player_class == PC_ENGINEER && p.wire_ps.weapon == WP_PLIERS && p.seat.is_none()
        });
        if !holds_pliers {
            return;
        }
        let Some((idx, team)) = self.pliers_charge_target(client_num) else {
            return;
        };
        let o = &self.ordnance.live[idx];
        let actionable = if o.armed {
            o.team != team
        } else {
            o.team == team
        };
        if !actionable {
            return;
        }
        let val = o.progress.clamp(0, 255);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.server_cursor_hint = HINT_DISARM;
            p.wire_ps.server_cursor_hint_val = val;
        }
    }

    pub(in crate::vehicles) fn pliers_charge_work(&mut self, engineer: i32, level_time: i32) {
        let target = self.pliers_charge_target(engineer);
        let Some((idx, team)) = target else {
            return;
        };
        // Map objectives (S2): no dynamite at friendly objectives; announce planted / defused.
        let (charge_pos, charge_kind, charge_armed, charge_team) = {
            let o = &self.ordnance.live[idx];
            (o.origin, o.spec.kind, o.armed, o.team)
        };
        let mut objective_note: Option<String> = None;
        if charge_kind == OrdnanceKind::Dynamite {
            if !charge_armed && charge_team == team {
                match self.objectives_arm_check(team, charge_pos) {
                    Err(msg) => {
                        self.ordnance.notify(engineer, msg);
                        return;
                    }
                    Ok(Some(name)) => {
                        objective_note = Some(format!(
                            "cp \"{} dynamite planted at the {name}!\"",
                            crate::objectives::team_label(team)
                        ));
                    }
                    Ok(None) => {}
                }
            } else if charge_armed && charge_team != team {
                objective_note = self
                    .objective_name_near(charge_pos)
                    .map(|name| format!("cp \"Dynamite defused at the {name}!\""));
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
            if let Some(note) = objective_note.take() {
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
            }
        } else if o.team != team && level_time >= o.armed_at_ms.saturating_add(1_000) {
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
            self.ordnance
                .notify(engineer, format!("cp \"{name} defused!\""));
            if let Some(note) = objective_note.take() {
                self.ordnance.notify(-1, note);
            }
        }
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
}
