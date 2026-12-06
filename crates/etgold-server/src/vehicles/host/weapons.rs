//! Infantry hitscan, melee backstab, bullet spread, scoped sway, and antilag resolution.

#[cfg(test)]
mod tests;
mod vehicle_fire;

use etgold_net::EntityState;
use etgold_physics::bg_classes::{
    PC_COVERTOPS, WP_AMMO, WP_FLAMETHROWER, WP_MEDIC_SYRINGE, WP_MEDKIT, WP_MOBILE_BROWNING,
    WP_MOBILE_MG42, WP_SATCHEL_DET,
};
use etgold_physics::bg_rules::scoped_sway_angles;
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, EV_FIRE_WEAPON, EntityFlags, MASK_SHOT, PmFlags, PmType,
    SURF_NOIMPACT, VehicleType, angle_vectors, vehicle_world_bounds_with_spec,
};
use glam::Vec3;

use self::vehicle_fire::{rewound_vehicle_bounds, rewound_vehicle_occupant_origin};
use super::NativeVehicleGameHost;
use super::xp_stats::{HitRegion, mod_to_ws};
use crate::game_abi::HostCombatEvent;
use crate::interest::EntityTeam;
use crate::vehicles::combat::{DamageCause, FiredShot, GIB_HEALTH, Knockback, MOD_BACKSTAB};
use crate::vehicles::hitbox::{
    EV_BULLET, EV_LOSE_HAT, EV_MISSILE_HIT, EV_PLAYER_HIT, HIT_BODYSHOT, HIT_HEADSHOT, HIT_NONE,
    HitPose, PlayerTrace, mod_is_melee, mod_weapon_icon, snap_vector_towards,
};
use crate::vehicles::ordnance::{
    EV_MISSILE_MISS, PW_INVULNERABLE, PackKind, dir_to_byte, means_of_death as mods, ordnance_spec,
    temp_event_state,
};
use crate::vehicles::player::{
    BULLET_RANGE, BulletWeapon, HitscanShot, WP_BINOCULARS, WP_PLIERS, bullet_weapon_params,
    hitscan_player_damage,
};
use crate::vehicles::vehicle_state::{VEHICLE_WEAPON_MAX_RANGE, ray_aabb_distance};

/// Free entity slots kept back from cosmetic hit events (`EV_BULLET`, knife impacts) so heavy
/// fire never starves projectiles, packs and obituaries.
const HIT_EVENT_POOL_RESERVE: usize = 96;

impl NativeVehicleGameHost {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn apply_hitscan_ray(
        &mut self,
        shooter_client: i32,
        pass_ent: i32,
        origin: Vec3,
        dir: Vec3,
        damage: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let shot = HitscanShot {
            damage,
            range: VEHICLE_WEAPON_MAX_RANGE,
            falloff: false,
            headshot_bonus: false,
            antilag: true,
            cause: DamageCause::new(mods::MOD_MACHINEGUN, 0),
        };
        self.apply_hitscan_shot(
            shooter_client,
            pass_ent,
            origin,
            dir,
            shot,
            level_time,
            world,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn apply_hitscan_shot(
        &mut self,
        shooter_client: i32,
        pass_ent: i32,
        origin: Vec3,
        dir: Vec3,
        shot: HitscanShot,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let damage = shot.damage;
        if let Some(ws) = mod_to_ws(shot.cause.mod_id, shot.cause.weapon)
            && let Some(p) = self.players.get_mut(&shooter_client)
            && !p.spectator
        {
            p.stats.weapons[ws].shots = p.stats.weapons[ws].shots.saturating_add(1);
        }
        let (base_rewind_ms, _) = self.shooter_antilag_target(shooter_client, level_time);
        let any_vehicle_rewind =
            base_rewind_ms > 0 || self.shooter_has_sparse_interp_delays(shooter_client);
        let end = origin + dir * shot.range.clamp(0.0, VEHICLE_WEAPON_MAX_RANGE);
        let full_tr = world.trace_world_and_entities(
            origin,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            pass_ent,
            MASK_SHOT,
            false,
        );
        let world_tr = if self.vehicle_index(full_tr.entity_num).is_some() {
            world.box_trace(origin, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SHOT)
        } else {
            full_tr
        };
        let world_max_t = origin.distance(world_tr.end_pos);

        let mut closest_veh_hit: Option<(usize, i32, f32)> = None;
        if any_vehicle_rewind {
            for (idx, v) in self.vehicles.iter().enumerate() {
                if v.entity_num == pass_ent || v.dormant {
                    continue;
                }
                let (veh_rewind_ms, veh_antilag_time) = self.target_antilag_rewind(
                    shooter_client,
                    v.entity_num,
                    base_rewind_ms,
                    level_time,
                );
                let (bmin, bmax) = if veh_rewind_ms > 0 {
                    rewound_vehicle_bounds(v, level_time, veh_antilag_time, veh_rewind_ms)
                        .unwrap_or_else(|| vehicle_world_bounds_with_spec(&v.move_state, &v.spec))
                } else {
                    vehicle_world_bounds_with_spec(&v.move_state, &v.spec)
                };
                if let Some(t) = ray_aabb_distance(origin, dir, bmin, bmax, world_max_t)
                    && closest_veh_hit.is_none_or(|(_, _, best)| t < best)
                {
                    closest_veh_hit = Some((idx, v.entity_num, t));
                }
            }
        } else if let Some(hit_idx) = self.vehicle_index(full_tr.entity_num)
            && full_tr.entity_num != pass_ent
        {
            closest_veh_hit = Some((
                hit_idx,
                full_tr.entity_num,
                origin.distance(full_tr.end_pos),
            ));
        }

        let solid_max_t = closest_veh_hit.map_or(world_max_t, |(_, _, vt)| world_max_t.min(vt));
        let shooter_team = self
            .players
            .get(&shooter_client)
            .map_or(EntityTeam::Neutral, |p| p.team);
        // `G_HistoricalTraceBegin`: foot players are rewound to what the shooter saw (`g_antilag`).
        let allow_player_rewind = shot.antilag && self.infantry_antilag;

        let mut hit_player: Option<(i32, PlayerTrace)> = None;
        for (&cid, player) in &self.players {
            // Wounded bodies stay in the trace (`G_TempTraceIgnoreBodies` only skips corpses);
            // gibbed and limbo players are gone.
            if cid == shooter_client
                || player.spectator
                || player.health <= GIB_HEALTH
                || player.pm_ps.pm_flags.contains(PmFlags::LIMBO)
            {
                continue;
            }
            if shooter_team != EntityTeam::Neutral && player.team == shooter_team {
                continue;
            }
            let mut pose = HitPose::of(&player.pm_ps, level_time);
            pose.origin = player.wire_ps.origin;
            if player.health <= 0 {
                pose.eflags.insert(EntityFlags::DEAD);
            }
            let mut allow_past_own_truck_hull: Option<i32> = None;
            if let Some(seat) = player.seat {
                let Some(v) = self.vehicle_by_entity(seat.vehicle_entity_num) else {
                    continue;
                };
                let seat_spec = v.spec.seats.get(usize::from(seat.seat_index));
                let exposed = seat_spec.is_some_and(|s| s.exposed);
                if !exposed {
                    // Enclosed seat (e.g. Tank driver) is protected from small-arms fire.
                    continue;
                }
                if !v.spec.tracked || seat_spec.is_some_and(|s| s.can_fire_personal_weapon) {
                    // Open-top / open-bed occupants sit inside the hull AABB and remain hittable
                    // past the vehicle's own solid hull.
                    allow_past_own_truck_hull = Some(seat.vehicle_entity_num);
                }
                // Clients render seated crew attached to their parent vehicle's interpolated pose,
                // so the vehicle's sparse interpolation delay governs their rewind time.
                let (occ_rewind_ms, occ_antilag_time) = self.target_antilag_rewind(
                    shooter_client,
                    seat.vehicle_entity_num,
                    base_rewind_ms,
                    level_time,
                );
                if occ_rewind_ms > 0
                    && let Some(rewound) = rewound_vehicle_occupant_origin(
                        v,
                        cid,
                        seat.seat_index,
                        level_time,
                        occ_antilag_time,
                        occ_rewind_ms,
                    )
                {
                    pose.origin = rewound;
                }
            } else if allow_player_rewind
                && player.health > 0
                && player.pm_ps.pm_type == PmType::Normal
            {
                let (player_rewind_ms, player_antilag_time) =
                    self.target_antilag_rewind(shooter_client, cid, base_rewind_ms, level_time);
                if player_rewind_ms > 0 {
                    // `G_AdjustSingleClientPosition` (only `G_AntilagSafe` clients move).
                    pose = player.antilag.pose_at(player_antilag_time, pose);
                }
            }

            let effective_max_t = match (allow_past_own_truck_hull, closest_veh_hit) {
                (Some(truck_ent), Some((_, hit_ent, _))) if hit_ent == truck_ent => world_max_t,
                _ => solid_max_t,
            };

            if let Some(tr) = pose.trace(origin, dir, effective_max_t)
                && hit_player.is_none_or(|(_, best)| tr.distance < best.distance)
            {
                hit_player = Some((cid, tr));
            }
        }

        if let Some((victim, tr)) = hit_player {
            self.hitscan_hit_player(
                shooter_client,
                victim,
                origin,
                dir,
                tr,
                shot,
                level_time,
                world,
            );
            return;
        }

        self.push_combat_event(HostCombatEvent {
            attacker: shooter_client,
            victim: -1,
            hit: false,
            headshot: false,
            indirect: false,
            damage: 0,
            time_ms: level_time,
        });
        self.mg42_bullet_hit(full_tr.entity_num, shooter_client, damage, world);
        self.world_ents_bullet_hit(
            full_tr.entity_num,
            shooter_client,
            damage,
            shot.cause.mod_id,
            level_time,
            world,
        );

        // Impact feedback for whatever stopped the round (`tr.entityNum`, `ENTITYNUM_NONE` when
        // nothing did).
        let (impact_ent, impact_t, normal, no_impact) = match closest_veh_hit {
            Some((_, ent, t)) => (ent, t, -dir, false),
            None if world_tr.fraction < 1.0 => (
                world_tr.entity_num,
                world_max_t,
                world_tr.plane_normal,
                world_tr.surface_flags & SURF_NOIMPACT != 0,
            ),
            None => (ENTITYNUM_NONE, world_max_t, -dir, true),
        };
        let impact = origin + dir * impact_t;
        if mod_is_melee(shot.cause.mod_id) {
            // `Weapon_Knife`: `EV_MISSILE_MISS` on world / non-client contact, nothing on a miss
            // or a `SURF_NOIMPACT` surface.
            if !no_impact && impact.is_finite() {
                let mut es = temp_event_state(0, impact, EV_MISSILE_MISS, dir_to_byte(normal));
                es.other_entity_num = impact_ent;
                es.weapon = shot.cause.weapon;
                es.client_num = shooter_client;
                self.spawn_hit_feedback(es, level_time);
            }
        } else {
            self.spawn_bullet_event(
                shooter_client,
                impact_ent,
                origin,
                impact,
                shot,
                HIT_NONE,
                level_time,
            );
        }

        // Light weapons can still damage enemy (or unoccupied friendly) soft-skinned vehicles
        // (`bullet > 0.0`), while built-in Transport Truck keeps its exact `damage / 2` formula.
        if let Some((hit_idx, hit_ent, _)) = closest_veh_hit
            && !self.is_occupied_friendly_vehicle(hit_idx, shooter_team)
        {
            let v = &self.vehicles[hit_idx];
            let hull_dmg = if v.spec.legacy_vehicle_type == Some(VehicleType::TransportTruck) {
                damage / 2
            } else {
                let mult = v.spec.damage_multipliers.bullet;
                if mult > 0.0 {
                    ((damage as f32) * mult).round() as i32
                } else {
                    0
                }
            };
            if hull_dmg > 0 {
                self.damage_vehicle_by(shooter_client, hit_ent, hull_dmg, level_time, world);
            }
        }
    }

    /// `G_DamageExt` for a hitscan or knife hit on a client: `IsHeadShot` (living, damageable
    /// target, `modTable.isHeadshot`), head-shot damage with falloff and the first-shot helmet,
    /// `EF_HEADSHOT` + `EV_LOSE_HAT`, then the hit feedback: `EV_BULLET` carrying the hit sound
    /// (`Bullet_Fire_Extended`) or, for the knife, `EV_MISSILE_HIT` + `EV_PLAYER_HIT`.
    #[allow(clippy::too_many_arguments)]
    fn hitscan_hit_player(
        &mut self,
        shooter_client: i32,
        victim: i32,
        origin: Vec3,
        dir: Vec3,
        tr: PlayerTrace,
        shot: HitscanShot,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((alive, invulnerable, first_headshot)) = self.players.get(&victim).map(|p| {
            (
                p.health > 0,
                p.wire_ps.powerups[PW_INVULNERABLE] > level_time,
                !p.pm_ps.eflags.contains(EntityFlags::HEADSHOT),
            )
        }) else {
            return;
        };
        let headshot = tr.head && alive && !invulnerable && shot.headshot_bonus;
        let melee = mod_is_melee(shot.cause.mod_id);
        let (damage, mod_id) = if melee {
            self.knife_damage(shooter_client, victim, shot)
        } else {
            (
                hitscan_player_damage(shot, tr.distance, headshot, first_headshot),
                shot.cause.mod_id,
            )
        };
        // `hitEventType`: nothing for a protected target (`G_DamageExt` returns first).
        let hit_type = if invulnerable {
            HIT_NONE
        } else if headshot {
            HIT_HEADSHOT
        } else {
            HIT_BODYSHOT
        };
        // `G_LogRegionHit` regions (stats only in ET).
        let (region, hit_region) = if headshot {
            ("head", Some(HitRegion::Head))
        } else if !alive || !shot.headshot_bonus {
            ("none", None)
        } else if tr.legs {
            ("legs", Some(HitRegion::Legs))
        } else if tr.arms {
            ("arms", Some(HitRegion::Arms))
        } else {
            ("body", Some(HitRegion::Body))
        };
        tracing::trace!(shooter_client, victim, damage, region, "hitscan hit");
        if alive && !invulnerable {
            self.record_weapon_hit(
                shooter_client,
                victim,
                shot.cause.weapon,
                mod_id,
                headshot,
                hit_region,
            );
        }

        if headshot && let Some(p) = self.players.get_mut(&victim) {
            if first_headshot {
                p.add_client_event(EV_LOSE_HAT, dir_to_byte(dir));
            }
            p.pm_ps.eflags.insert(EntityFlags::HEADSHOT);
            p.wire_ps.e_flags |= EntityFlags::HEADSHOT.bits() as i32;
        }
        self.push_combat_event(HostCombatEvent {
            attacker: shooter_client,
            victim,
            hit: true,
            headshot,
            indirect: false,
            damage,
            time_ms: level_time,
        });
        let cause = DamageCause {
            mod_id,
            headshot,
            ..shot.cause
        };
        // `G_DamageExt` knockback: bullets push along the shot (`Bullet_Fire_Extended` passes
        // `forward`); `Weapon_Knife` passes `vec3_origin`, which only sets `PMF_TIME_KNOCKBACK`.
        // The push scales with the falloff damage before the head-shot bonus.
        let knockback = if melee {
            Knockback {
                dir: Vec3::ZERO,
                take: damage,
                half: false,
            }
        } else {
            Knockback {
                dir,
                take: hitscan_player_damage(shot, tr.distance, false, first_headshot),
                half: false,
            }
        };
        let _ = self.damage_player_ext(
            victim,
            shooter_client,
            damage,
            cause,
            Some(origin),
            Some(knockback),
            level_time,
            world,
        );

        let impact = origin + dir * tr.distance;
        if mod_is_melee(shot.cause.mod_id) {
            if impact.is_finite() {
                let mut es = temp_event_state(0, impact, EV_MISSILE_HIT, dir_to_byte(tr.normal));
                es.other_entity_num = victim;
                es.weapon = shot.cause.weapon;
                es.client_num = shooter_client;
                self.spawn_hit_feedback(es, level_time);
            }
            if hit_type != HIT_NONE
                && let Some(p) = self.players.get_mut(&shooter_client)
            {
                p.add_client_event(EV_PLAYER_HIT, hit_type);
            }
        } else {
            self.spawn_bullet_event(
                shooter_client,
                victim,
                origin,
                impact,
                shot,
                hit_type,
                level_time,
            );
        }
    }

    /// `Weapon_Knife` damage and MOD: the table damage (10), doubled for covert ops, or 100 and
    /// `MOD_BACKSTAB` when the victim faces away (`G_GetEnemyPosition` == `POSITION_BEHIND`,
    /// wounded bodies included), then `+ rand() % 5`.
    fn knife_damage(&mut self, shooter: i32, victim: i32, shot: HitscanShot) -> (i32, i32) {
        let Some((class, attacker_angles)) = self
            .players
            .get(&shooter)
            .map(|p| (p.player_class, p.pm_ps.view_angles))
        else {
            return (shot.damage, shot.cause.mod_id);
        };
        let target_angles = self.players.get(&victim).map(|p| p.pm_ps.view_angles);
        let mut damage = shot.damage.max(0);
        let mut mod_id = shot.cause.mod_id;
        if class == PC_COVERTOPS {
            damage <<= 1;
        }
        if target_angles.is_some_and(|t| knife_from_behind(attacker_angles, t)) {
            damage = 100;
            mod_id = MOD_BACKSTAB;
        }
        // `rand() % 5`: uniform 0..=4.
        let roll = (((self.crandom() + 1.0) * 2.5) as i32).clamp(0, 4);
        (damage + roll, mod_id)
    }

    /// `Bullet_Fire_Extended`'s `G_TempEntity(impactPos, EV_BULLET)`: `otherEntityNum` shooter,
    /// `otherEntityNum2` hit entity, `modelindex` hit sound, `weapon` the MOD's icon.
    #[allow(clippy::too_many_arguments)]
    fn spawn_bullet_event(
        &mut self,
        shooter_client: i32,
        hit_entity: i32,
        origin: Vec3,
        impact: Vec3,
        shot: HitscanShot,
        hit_type: i32,
        level_time: i32,
    ) {
        if !impact.is_finite() || !origin.is_finite() {
            return;
        }
        let impact = snap_vector_towards(impact, origin);
        let mut es = temp_event_state(0, impact, EV_BULLET, 0);
        es.other_entity_num = shooter_client;
        es.other_entity_num2 = hit_entity;
        es.weapon = mod_weapon_icon(shot.cause.mod_id, shot.cause.weapon);
        es.modelindex = hit_type;
        self.spawn_hit_feedback(es, level_time);
    }

    /// Spawn a cosmetic hit temp event unless it would eat the slots ordnance, packs and
    /// obituaries need (ET grows `level.num_entities`; the Native pool is fixed).
    fn spawn_hit_feedback(&mut self, es: EntityState, level_time: i32) {
        if self.ordnance.pool.available(level_time) <= HIT_EVENT_POOL_RESERVE {
            tracing::trace!("entity pool low; hit feedback event dropped");
            return;
        }
        let _ = self.ordnance.spawn_temp_event(es, level_time);
    }

    /// `ClientEndFrame` -> `G_StoreClientPosition`: one antilag marker per client and frame.
    /// Clients that are not `G_AntilagSafe` (dead, limbo, seated, not `PM_NORMAL`) drop theirs so
    /// a rewind never reaches across a respawn.
    pub(in crate::vehicles) fn record_player_antilag(&mut self, level_time: i32) {
        for p in self.players.values_mut() {
            let safe = !p.spectator
                && p.seat.is_none()
                && p.health > 0
                && p.pm_ps.pm_type == PmType::Normal
                && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO);
            if safe {
                let mut pose = HitPose::of(&p.pm_ps, level_time);
                pose.origin = p.wire_ps.origin;
                p.antilag.record(pose);
            } else {
                p.antilag.clear();
            }
        }
    }

    /// g_weapon.c `CalcMuzzlePoints` + `Bullet_Fire` / `Bullet_Endpos`: scoped weapons fire
    /// down the swaying scope view with no random spread; everything else spreads by
    /// `aimSpreadScale + 0.15` (capped at 1), x2 in the air, while rifles always use their fixed
    /// table spread (`WEAPON_TYPE_RIFLE` -> `aimSpreadScale = 1`, applied last).
    #[allow(clippy::too_many_arguments)]
    fn bullet_direction(
        &mut self,
        weapon: i32,
        bw: BulletWeapon,
        angles: Vec3,
        aim_spread: i32,
        airborne: bool,
        braced: bool,
        level_time: i32,
    ) -> Option<Vec3> {
        let angles = if bw.scoped && self.bullet_spread {
            scoped_sway_angles(angles, aim_spread, level_time)
        } else {
            angles
        };
        let (forward, right, up) = angle_vectors(angles);
        let forward = forward.normalize_or_zero();
        if forward == Vec3::ZERO {
            return None;
        }
        if bw.scoped || !self.bullet_spread || bw.spread <= 0.0 {
            return Some(forward);
        }
        let mut aim_scale = (aim_spread as f32 / 255.0 + 0.15).min(1.0);
        if airborne {
            aim_scale = 2.0;
        }
        if bw.rifle {
            aim_scale = 1.0;
        }
        let mut spread = bw.spread * aim_scale;
        if braced && (weapon == WP_MOBILE_MG42 || weapon == WP_MOBILE_BROWNING) {
            spread *= 0.6;
        }
        let r = self.crandom() * spread;
        let u = self.crandom() * spread;
        let spread_dir = (forward * BULLET_RANGE + right * r + up * u).normalize_or_zero();
        Some(if spread_dir == Vec3::ZERO {
            forward
        } else {
            spread_dir
        })
    }

    pub(super) fn fire_infantry_weapon(
        &mut self,
        client_num: i32,
        shot: FiredShot,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let weapon = shot.weapon;
        let aim_spread = shot.aim_spread;
        let Some((eye, angles, airborne, braced)) = self.players.get(&client_num).map(|p| {
            (
                p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                p.pm_ps.view_angles,
                p.pm_ps.ground_entity_num == ENTITYNUM_NONE,
                p.pm_ps.pm_flags.contains(PmFlags::DUCKED)
                    || p.pm_ps.eflags.contains(EntityFlags::PRONE),
            )
        }) else {
            return;
        };
        if !eye.is_finite() || !angles.is_finite() {
            return;
        }

        // `PM_Weapon` raises `EV_FIRE_WEAPON` with parm 1 for a zoomed field ops (binoculars).
        if shot.event == EV_FIRE_WEAPON && shot.parm == 1 {
            self.call_artillery(client_num, level_time, world);
            return;
        }
        match weapon {
            WP_MEDKIT => return self.throw_pack(client_num, PackKind::Health, level_time, world),
            WP_AMMO => return self.throw_pack(client_num, PackKind::Ammo, level_time, world),
            WP_MEDIC_SYRINGE => return self.syringe_revive(client_num, level_time, world),
            WP_SATCHEL_DET => return self.detonate_satchels(client_num, level_time, world),
            // Emplaced guns first, like `Weapon_Engineer`.
            WP_PLIERS if self.mg42_try_repair(client_num, level_time, world) => return,
            WP_PLIERS => return self.pliers_charge_work(client_num, level_time, world),
            WP_BINOCULARS => return,
            WP_FLAMETHROWER => return self.fire_flamethrower(client_num, level_time, world),
            _ => {}
        }
        if let Some(spec) = ordnance_spec(weapon) {
            self.launch_ordnance(client_num, spec, shot.fuse_ms, level_time, world);
            return;
        }

        let Some(bw) = bullet_weapon_params(weapon) else {
            return;
        };
        let Some(dir) =
            self.bullet_direction(weapon, bw, angles, aim_spread, airborne, braced, level_time)
        else {
            return;
        };
        let shot = HitscanShot::for_bullet_weapon(weapon, bw);
        self.apply_hitscan_shot(client_num, client_num, eye, dir, shot, level_time, world);
    }
}

/// g_misc.c `G_GetEnemyPosition` == `POSITION_BEHIND`: both players' level (pitch-free) view
/// directions agree by more than 0.6, i.e. the attacker stands behind the target.
fn knife_from_behind(attacker_angles: Vec3, target_angles: Vec3) -> bool {
    let level = |a: Vec3| angle_vectors(Vec3::new(0.0, a.y, a.z)).0;
    level(attacker_angles).dot(level(target_angles)) > 0.6
}
