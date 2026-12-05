use std::sync::Arc;

use etgold_net::EntityState;
use etgold_physics::bg_classes::{
    PC_COVERTOPS, WP_AMMO, WP_FLAMETHROWER, WP_MEDIC_SYRINGE, WP_MEDKIT, WP_MOBILE_BROWNING,
    WP_MOBILE_MG42, WP_PANZERFAUST, WP_SATCHEL_DET,
};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, EV_FIRE_WEAPON, EntityFlags, MASK_SHOT, PmFlags, PmType,
    SURF_NOIMPACT, VehicleType, angle_vectors, snap_vector, vehicle_cannon_muzzle_with_spec,
    vehicle_top_mg_muzzle_with_spec, vehicle_world_bounds_with_spec, weapon_entry,
};
use glam::Vec3;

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
    self, EV_MISSILE_MISS, Launch, LiveOrdnance, OrdnanceKind, OrdnanceSpec, PW_INVULNERABLE,
    PackKind, Path, TANK_SHELL_SPEED, dir_to_byte, means_of_death as mods, ordnance_spec,
    temp_event_state,
};
use crate::vehicles::player::{
    BULLET_RANGE, BulletWeapon, HitscanShot, PASSENGER_WEAPON_INTERVAL_MS, WP_BINOCULARS,
    WP_PLIERS, bullet_weapon_params, clamp_i16, hitscan_player_damage, weapon_slot,
};
use crate::vehicles::vehicle_state::{
    ServerVehicle, VEHICLE_WEAPON_MAX_RANGE, VehicleAntilagSample, VehicleSoundEvent,
    VehicleSoundKind, ray_aabb_distance,
};

/// Free entity slots kept back from cosmetic hit events (`EV_BULLET`, knife impacts) so heavy
/// fire never starves projectiles, packs and obituaries.
const HIT_EVENT_POOL_RESERVE: usize = 96;

/// Minimum duration (ms) of a single horn tap (#180), so a brief `+attack` press or a single-tick
/// bot passenger call plays a distinct audible honk across several 50 ms snapshots.
pub(in crate::vehicles) const VEHICLE_HORN_TAP_MS: i32 = 450;

/// Extension window (ms) refreshed on every tick while the driver holds `+attack` (#180). Spans
/// several 50 ms snapshots so a dropped snapshot never breaks the looping horn, while releasing
/// `+attack` stops the horn promptly.
pub(in crate::vehicles) const VEHICLE_HORN_HOLD_MS: i32 = 200;

impl NativeVehicleGameHost {
    /// Sound `vehicle_idx`'s horn: `+attack` from a seat with no weapon (the driver seat of an
    /// unarmed vehicle), for humans and bot drivers calling passengers alike (#180). Holding
    /// `+attack` keeps `VEHICLE_FLAG_HORN` raised continuously so clients loop the horn sound until
    /// released; a brief tap holds the flag for at least [`VEHICLE_HORN_TAP_MS`]. Returns `true`
    /// while the horn is active (`false` for a wreck / dormant pad).
    pub(in crate::vehicles) fn sound_vehicle_horn(
        &mut self,
        vehicle_idx: usize,
        level_time: i32,
    ) -> bool {
        let Some(v) = self.vehicles.get_mut(vehicle_idx) else {
            return false;
        };
        if v.dormant || v.is_destroyed() {
            return false;
        }
        // Guard against stale timestamps left over from before a level-time reset (map restart).
        let remaining = v.horn_until_ms.saturating_sub(level_time);
        if remaining <= 0 || remaining > VEHICLE_HORN_TAP_MS {
            v.horn_until_ms = level_time.saturating_add(VEHICLE_HORN_TAP_MS);
        } else {
            v.horn_until_ms = v
                .horn_until_ms
                .max(level_time.saturating_add(VEHICLE_HORN_HOLD_MS));
        }
        v.horn_ready_time = level_time;
        true
    }

    pub(in crate::vehicles) fn fire_tank_cannon(
        &mut self,
        vehicle_idx: usize,
        shooter_client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let spec = Arc::clone(&self.vehicles[vehicle_idx].spec);
        if spec.main_cannon_damage <= 0 || level_time < self.vehicles[vehicle_idx].cannon_ready_time
        {
            return;
        }
        let Some((muzzle, dir)) =
            vehicle_cannon_muzzle_with_spec(&self.vehicles[vehicle_idx].move_state, &spec)
        else {
            return;
        };
        let dir = dir.normalize_or_zero();
        if !muzzle.is_finite() || !dir.is_finite() || dir.length_squared() < 1e-4 {
            return;
        }
        let vehicle_ent = self.vehicles[vehicle_idx].entity_num;
        self.vehicles[vehicle_idx].cannon_ready_time =
            level_time.saturating_add(spec.main_cannon_reload_ms);
        self.vehicles[vehicle_idx].cannon_fire_pending = true;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num: vehicle_ent,
            kind: VehicleSoundKind::MainCannonFire,
            origin: muzzle,
            server_time_ms: level_time,
        });

        let shooter_team = self
            .players
            .get(&shooter_client)
            .map_or(EntityTeam::Neutral, |p| p.team);
        let shell_spec = OrdnanceSpec {
            kind: OrdnanceKind::TankShell,
            weapon: WP_PANZERFAUST,
            splash_damage: spec.main_cannon_damage,
            splash_radius: spec.main_cannon_splash_radius.max(1.0),
            means_of_death: mods::MOD_EXPLOSIVE,
        };

        // Check immediate muzzle clearance so point-blank shots detonate cleanly at the wall.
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
            return;
        }

        let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
            tracing::warn!(
                shooter_client,
                vehicle_ent,
                "ordnance entity pool exhausted; tank cannon shell discarded"
            );
            return;
        };
        let shell_speed =
            if self.vehicles[vehicle_idx].spec.legacy_vehicle_type == Some(VehicleType::Tank) {
                TANK_SHELL_SPEED
            } else if spec.main_cannon_speed > 0.0 {
                spec.main_cannon_speed
            } else {
                TANK_SHELL_SPEED
            };
        let mut delta = dir * shell_speed;
        snap_vector(&mut delta);
        // Ballistic `TR_GRAVITY` flight (cgame evaluates the same arc from the wire trajectory):
        // the shell leaves along the barrel and drops, so gunners must elevate at range.
        let launch = Launch {
            start: muzzle,
            path: Path::gravity(muzzle, delta, level_time),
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
    }

    pub(super) fn fire_tank_top_mg(
        &mut self,
        vehicle_idx: usize,
        shooter_client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let spec = Arc::clone(&self.vehicles[vehicle_idx].spec);
        if spec.top_mg_damage <= 0
            || self.vehicles[vehicle_idx].top_mg_overheated
            || level_time < self.vehicles[vehicle_idx].top_mg_next_fire_time
        {
            return;
        }
        let Some((muzzle, dir)) =
            vehicle_top_mg_muzzle_with_spec(&self.vehicles[vehicle_idx].move_state, &spec)
        else {
            return;
        };
        let vehicle_ent = self.vehicles[vehicle_idx].entity_num;
        self.vehicles[vehicle_idx].top_mg_next_fire_time =
            level_time.saturating_add(spec.top_mg_fire_interval_ms);
        self.vehicles[vehicle_idx].top_mg_heat = (self.vehicles[vehicle_idx].top_mg_heat
            + f32::from(spec.top_mg_heat_per_shot))
        .min(255.0);
        if self.vehicles[vehicle_idx].top_mg_heat >= 255.0 {
            self.vehicles[vehicle_idx].top_mg_overheated = true;
        }
        self.vehicles[vehicle_idx].mg_fire_pending = true;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num: vehicle_ent,
            kind: VehicleSoundKind::TopMgFire,
            origin: muzzle,
            server_time_ms: level_time,
        });

        self.apply_hitscan_ray(
            shooter_client,
            vehicle_ent,
            muzzle,
            dir,
            spec.top_mg_damage,
            level_time,
            world,
        );
    }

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

    pub(in crate::vehicles) fn reload_passenger_weapon(
        &mut self,
        client_num: i32,
        server_time: i32,
    ) {
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        if server_time < p.next_personal_fire_ms {
            return;
        }
        let wd = weapon_entry(p.pm_ps.weapon);
        if !wd.use_ammo || wd.max_clip <= 0 {
            return;
        }
        let clip = weapon_slot(wd.clip_index);
        let reserve = weapon_slot(wd.ammo_index);
        let need = wd.max_clip.saturating_sub(p.pm_ps.ammoclip[clip]).max(0);
        let take = need.min(p.pm_ps.ammo[reserve].max(0));
        if take <= 0 {
            return;
        }
        p.pm_ps.ammo[reserve] -= take;
        p.pm_ps.ammoclip[clip] += take;
        p.wire_ps.ammo[reserve] = clamp_i16(p.pm_ps.ammo[reserve]);
        p.wire_ps.ammoclip[clip] = clamp_i16(p.pm_ps.ammoclip[clip]);
        p.next_personal_fire_ms =
            server_time.saturating_add(wd.reload_time.max(PASSENGER_WEAPON_INTERVAL_MS));
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn fire_passenger_weapon(
        &mut self,
        client_num: i32,
        vehicle_ent: i32,
        eye: Vec3,
        aim_angles: Vec3,
        server_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        if server_time < p.next_personal_fire_ms {
            return;
        }
        let weapon = p.pm_ps.weapon;
        let Some(bw) = bullet_weapon_params(weapon) else {
            return;
        };
        let wd = weapon_entry(weapon);
        if wd.use_ammo {
            let clip = weapon_slot(wd.clip_index);
            if p.pm_ps.ammoclip[clip] <= 0 {
                let reserve = weapon_slot(wd.ammo_index);
                let take = p.pm_ps.ammo[reserve].min(wd.max_clip).max(0);
                if take == 0 {
                    return;
                }
                p.pm_ps.ammo[reserve] -= take;
                p.pm_ps.ammoclip[clip] = take;
                p.wire_ps.ammo[reserve] = clamp_i16(p.pm_ps.ammo[reserve]);
                p.wire_ps.ammoclip[clip] = clamp_i16(take);
                p.next_personal_fire_ms =
                    server_time.saturating_add(wd.reload_time.max(PASSENGER_WEAPON_INTERVAL_MS));
                return;
            }
            p.pm_ps.ammoclip[clip] -= 1;
            p.wire_ps.ammoclip[clip] = clamp_i16(p.pm_ps.ammoclip[clip]);
        }
        p.next_personal_fire_ms =
            server_time.saturating_add(wd.next_shot_time.max(PASSENGER_WEAPON_INTERVAL_MS));
        // Firing never ends spawn / revive protection: ET only lets `PW_INVULNERABLE` expire.
        p.fired_since_spawn = true;
        p.push_entity_event(EV_FIRE_WEAPON, 0);
        let aim_spread = p.pm_ps.aim_spread_scale;
        let Some(dir) = self.bullet_direction(
            weapon,
            bw,
            aim_angles,
            aim_spread,
            false,
            false,
            server_time,
        ) else {
            return;
        };
        let shot = HitscanShot::for_bullet_weapon(weapon, bw);
        self.apply_hitscan_shot(client_num, vehicle_ent, eye, dir, shot, server_time, world);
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
                // so the vehicle's sparse interpolation delay governs their rewind time (#196).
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
        // A `misc_mg42` tripod stopped the round (S3).
        self.mg42_bullet_hit(full_tr.entity_num, shooter_client, damage, world);
        // A `func_explosive` brush stopped the round (#200).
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
    /// wounded bodies included), then `+ rand() % 5`. The assassin skill (exact kill / instagib)
    /// needs the skill system and is not granted on Native servers.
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
            // Emplaced guns first, like `Weapon_Engineer` (S3).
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

/// Interpolate (or pick the nearest) historical vehicle hull bounds at `target_time_ms`,
/// clamped to `[now_ms - max_rewind_ms, now_ms]`.
fn rewound_vehicle_bounds(
    v: &ServerVehicle,
    now_ms: i32,
    target_time_ms: i32,
    max_rewind_ms: i32,
) -> Option<(Vec3, Vec3)> {
    let min_allowed = now_ms.saturating_sub(max_rewind_ms.max(0));
    let clamped_time = target_time_ms.clamp(min_allowed, now_ms);
    let hist = &v.antilag_history;
    if hist.is_empty() {
        return None;
    }
    let Some(idx) = hist.iter().rposition(|s| s.server_time_ms <= clamped_time) else {
        return hist.front().map(|s| s.hull_bounds);
    };
    let older = &hist[idx];
    if let Some(newer) = hist.get(idx + 1) {
        let span = newer.server_time_ms.saturating_sub(older.server_time_ms);
        if span > 0 {
            let frac = (clamped_time.saturating_sub(older.server_time_ms) as f32 / span as f32)
                .clamp(0.0, 1.0);
            return Some((
                older.hull_bounds.0.lerp(newer.hull_bounds.0, frac),
                older.hull_bounds.1.lerp(newer.hull_bounds.1, frac),
            ));
        }
    }
    Some(older.hull_bounds)
}

/// Interpolate (or pick the nearest) historical exposed-occupant origin for
/// `(client_num, seat_index)` at `target_time_ms`, clamped to `[now_ms - max_rewind_ms, now_ms]`.
fn rewound_vehicle_occupant_origin(
    v: &ServerVehicle,
    client_num: i32,
    seat_index: u8,
    now_ms: i32,
    target_time_ms: i32,
    max_rewind_ms: i32,
) -> Option<Vec3> {
    let min_allowed = now_ms.saturating_sub(max_rewind_ms.max(0));
    let clamped_time = target_time_ms.clamp(min_allowed, now_ms);
    let find_occ = |sample: &VehicleAntilagSample| {
        sample
            .exposed_occupants_slice()
            .iter()
            .find(|&&(occ, sidx, _)| occ == client_num && sidx == seat_index)
            .map(|&(_, _, origin)| origin)
    };
    let hist = &v.antilag_history;
    if hist.is_empty() {
        return None;
    }
    let Some(idx) = hist.iter().rposition(|s| s.server_time_ms <= clamped_time) else {
        return hist.front().and_then(find_occ);
    };
    let older = &hist[idx];
    if let Some(newer) = hist.get(idx + 1) {
        let span = newer.server_time_ms.saturating_sub(older.server_time_ms);
        if span > 0
            && let (Some(a), Some(b)) = (find_occ(older), find_occ(newer))
        {
            let frac = (clamped_time.saturating_sub(older.server_time_ms) as f32 / span as f32)
                .clamp(0.0, 1.0);
            return Some(a.lerp(b, frac));
        }
        if newer.server_time_ms.saturating_sub(clamped_time)
            < clamped_time.saturating_sub(older.server_time_ms)
            && let Some(b) = find_occ(newer)
        {
            return Some(b);
        }
    }
    find_occ(older)
}

/// g_misc.c `G_GetEnemyPosition` == `POSITION_BEHIND`: both players' level (pitch-free) view
/// directions agree by more than 0.6, i.e. the attacker stands behind the target.
fn knife_from_behind(attacker_angles: Vec3, target_angles: Vec3) -> bool {
    let level = |a: Vec3| angle_vectors(Vec3::new(0.0, a.y, a.z)).0;
    level(attacker_angles).dot(level(target_angles)) > 0.6
}

/// `ZOOM_PITCH_*` / `ZOOM_YAW_*` (bg_public.h): scope sway amplitude per unit of
/// `aimSpreadScale`, the settled minimum, and frequency (Hz).
const ZOOM_PITCH_AMPLITUDE: f32 = 0.13;
const ZOOM_PITCH_FREQUENCY: f64 = 0.24;
const ZOOM_PITCH_MIN_AMPLITUDE: f32 = 0.1;
const ZOOM_YAW_AMPLITUDE: f32 = 0.7;
const ZOOM_YAW_FREQUENCY: f64 = 0.12;
const ZOOM_YAW_MIN_AMPLITUDE: f32 = 0.2;

/// g_weapon.c `CalcMuzzlePoints`: a scoped weapon's shot follows the scope sway the cgame draws,
/// a sine of `level.time` whose amplitude grows with `currentAimSpreadScale`
/// (`ps.aimSpreadScale / 255`) and never settles below the minimum.
fn scoped_sway_angles(angles: Vec3, aim_spread_scale: i32, level_time: i32) -> Vec3 {
    let scale = aim_spread_scale as f32 / 255.0;
    let seconds = f64::from(level_time) / 1000.0;
    let pitch_phase = seconds * ZOOM_PITCH_FREQUENCY * std::f64::consts::TAU;
    let yaw_phase = seconds * ZOOM_YAW_FREQUENCY * std::f64::consts::TAU;
    let pitch =
        (ZOOM_PITCH_AMPLITUDE * scale).max(ZOOM_PITCH_MIN_AMPLITUDE) * pitch_phase.sin() as f32;
    let yaw = (ZOOM_YAW_AMPLITUDE * scale).max(ZOOM_YAW_MIN_AMPLITUDE) * yaw_phase.sin() as f32;
    Vec3::new(angles.x + pitch, angles.y + yaw, angles.z)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use etgold_net::{InlineAreaMask, PlayerState, PlayerVehicleSeat, ProtocolProfile, Snapshot};
    use etgold_physics::bg_classes::{WP_GARAND_SCOPE, WP_K43_SCOPE, WP_KAR98, WP_MP40};
    use etgold_physics::{IbspCollisionWorld, PmovePlayerState, STAND_VIEWHEIGHT, STAT_HEALTH};

    use super::*;
    use crate::interest::{
        ClientInterestState, DEFAULT_MTU_PAYLOAD_LIMIT, DEFAULT_MTU_TRAILER_RESERVE,
        DEFAULT_SNAPSHOT_MTU_BUDGET, DynamicMtuBudget, ObserverView, SpatialGrid,
        select_entities_with_dynamic_mtu,
    };
    use crate::timing::MAX_ANTILAG_REWIND_MS;
    use crate::vehicles::player::NativePlayer;
    use crate::vehicles::spawns::parse_vehicle_spawns;
    use crate::vehicles::vehicle_state::VEHICLE_ENTITY_BASE;

    /// Largest lateral offset (at `BULLET_RANGE`) over 400 shots looking down +X.
    fn max_spread(
        host: &mut NativeVehicleGameHost,
        weapon: i32,
        aim_spread: i32,
        airborne: bool,
    ) -> f32 {
        let bw = bullet_weapon_params(weapon).expect("bullet weapon");
        (0..400)
            .filter_map(|_| {
                host.bullet_direction(weapon, bw, Vec3::ZERO, aim_spread, airborne, false, 0)
            })
            .map(|d| (d.y / d.x).abs().max((d.z / d.x).abs()) * BULLET_RANGE)
            .fold(0.0, f32::max)
    }

    #[test]
    fn rifles_use_fixed_spread_while_smgs_scale_with_aim_spread() {
        let mut host = NativeVehicleGameHost::new();
        // Settled: SMGs tighten to `0.15 * spread`, rifles keep the full 250.
        assert!(max_spread(&mut host, WP_MP40, 0, false) <= 400.0 * 0.15 + 0.5);
        assert!(max_spread(&mut host, WP_KAR98, 0, false) > 200.0);
        // Airborne doubles SMG spread but not rifle spread (the rifle rule is applied last).
        assert!(max_spread(&mut host, WP_MP40, 0, true) > 600.0);
        assert!(max_spread(&mut host, WP_KAR98, 255, true) <= 250.0 + 0.5);
        assert!(bullet_weapon_params(WP_KAR98).is_some_and(|b| b.rifle));
        assert!(bullet_weapon_params(WP_MOBILE_MG42).is_some_and(|b| !b.rifle));
    }

    #[test]
    fn scoped_shots_follow_the_scope_sway() {
        // `sin(0) == 0`: no sway at level time 0.
        assert_eq!(scoped_sway_angles(Vec3::ZERO, 255, 0), Vec3::ZERO);
        // A quarter yaw period (1 / (4 * 0.12) s): full yaw amplitude, settled vs. unsettled.
        let quarter = 2_083;
        let settled = scoped_sway_angles(Vec3::ZERO, 0, quarter);
        let moving = scoped_sway_angles(Vec3::ZERO, 255, quarter);
        assert!(
            (settled.y - ZOOM_YAW_MIN_AMPLITUDE).abs() < 1e-3,
            "{settled:?}"
        );
        assert!((moving.y - ZOOM_YAW_AMPLITUDE).abs() < 1e-3, "{moving:?}");
        assert!(settled.x.abs() <= ZOOM_PITCH_MIN_AMPLITUDE + 1e-6);

        // The shot itself leaves along the swayed view, without random spread.
        let mut host = NativeVehicleGameHost::new();
        for weapon in [WP_K43_SCOPE, WP_GARAND_SCOPE] {
            let bw = bullet_weapon_params(weapon).expect("scoped");
            let dir = host
                .bullet_direction(weapon, bw, Vec3::ZERO, 255, false, false, quarter)
                .expect("dir");
            let (forward, _, _) = angle_vectors(moving);
            assert!(dir.distance(forward.normalize()) < 1e-5);
        }
    }

    #[test]
    fn backstab_needs_the_target_facing_away() {
        let yaw = |y: f32| Vec3::new(0.0, y, 0.0);
        assert!(knife_from_behind(yaw(0.0), yaw(0.0)));
        assert!(
            knife_from_behind(yaw(10.0), Vec3::new(-60.0, 40.0, 0.0)),
            "pitch ignored"
        );
        assert!(
            !knife_from_behind(yaw(0.0), yaw(60.0)),
            "cos 60 = 0.5 is side-on"
        );
        assert!(!knife_from_behind(yaw(0.0), yaw(180.0)), "face to face");
    }

    fn make_foot_player(
        client_num: i32,
        origin: Vec3,
        velocity: Vec3,
        team: EntityTeam,
    ) -> NativePlayer {
        let pm_ps = PmovePlayerState {
            origin,
            velocity,
            view_height: STAND_VIEWHEIGHT,
            ..Default::default()
        };
        let mut wire_ps = PlayerState {
            client_num,
            origin,
            velocity,
            viewheight: STAND_VIEWHEIGHT,
            team_num: i32::from(team.wire_id()),
            ..Default::default()
        };
        wire_ps.stats[STAT_HEALTH] = 100;
        NativePlayer::new(pm_ps, wire_ps, team, 0, Vec3::ZERO)
    }

    fn set_player_motion(host: &mut NativeVehicleGameHost, client_num: i32, pos: Vec3, vel: Vec3) {
        if let Some(p) = host.players.get_mut(&client_num) {
            p.pm_ps.origin = pos;
            p.pm_ps.velocity = vel;
            p.wire_ps.origin = pos;
            p.wire_ps.velocity = vel;
        }
    }

    fn close_patrol_y_and_vel(tick: i32) -> (f32, f32) {
        // Triangle wave across `[-160, 160]` at 320 u/s (16 u per 50 ms tick) so the close target
        // stays well inside `NEAR_ENTITY_DISTANCE` (1024 u) and runs linearly over ticks 61..=80.
        let phase = (tick - 1).rem_euclid(40);
        if phase < 20 {
            let y = -160.0 + (phase + 1) as f32 * 16.0;
            (y, 320.0)
        } else {
            let y = 160.0 - (phase - 19) as f32 * 16.0;
            (y, -320.0)
        }
    }

    #[test]
    fn distant_throttled_moving_player_rewinds_by_ping_plus_sparse_interp_delay() {
        let world = IbspCollisionWorld::empty();
        let mut host = NativeVehicleGameHost::new();
        host.players.insert(
            0,
            make_foot_player(0, Vec3::ZERO, Vec3::ZERO, EntityTeam::Axis),
        );
        host.players.insert(
            1,
            make_foot_player(
                1,
                Vec3::new(3200.0, -640.0, 0.0),
                Vec3::new(0.0, 320.0, 0.0),
                EntityTeam::Allies,
            ),
        );
        host.players.insert(
            2,
            make_foot_player(
                2,
                Vec3::new(400.0, -160.0, 0.0),
                Vec3::new(0.0, 320.0, 0.0),
                EntityTeam::Allies,
            ),
        );

        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(0.0, 0.0, 40.0),
            chase_camera: None,
            velocity: Vec3::ZERO,
            team: EntityTeam::Axis,
            view_distance: 6000.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let baselines = BTreeMap::new();
        let mut grid = SpatialGrid::default();
        let mut interest_state = ClientInterestState::new();
        let mut prev_snap: Option<Snapshot> = None;

        for tick in 1..=80_i32 {
            let t = tick * 50;
            let far_y = -640.0 + 320.0 * (t as f32 / 1000.0);
            set_player_motion(
                &mut host,
                1,
                Vec3::new(3200.0, far_y, 0.0),
                Vec3::new(0.0, 320.0, 0.0),
            );
            let (close_y, close_vy) = close_patrol_y_and_vel(tick);
            set_player_motion(
                &mut host,
                2,
                Vec3::new(400.0, close_y, 0.0),
                Vec3::new(0.0, close_vy, 0.0),
            );
            host.last_frame_time = t;
            host.record_player_antilag(t);

            let tracked = host.tracked_entities(t);
            grid.rebuild(&tracked);
            let budget = DynamicMtuBudget {
                old_snap: prev_snap.as_ref(),
                baselines: &baselines,
                profile: ProtocolProfile::EtGoldNative,
                remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - 128,
                max_entities: usize::MAX,
            };
            let assembled = select_entities_with_dynamic_mtu(
                &world,
                &grid,
                &tracked,
                &observer,
                &mut interest_state,
                &budget,
            );
            prev_snap = Some(Snapshot {
                server_time: t,
                message_num: tick,
                delta_num: -1,
                snap_flags: 0,
                area_mask: InlineAreaMask::from_slice(&[0]),
                player_state: PlayerState::default(),
                entities: assembled.entities,
                server_command_num: 0,
                valid: true,
            });
        }

        let now = 4_000;
        let ping_ms = 100;
        host.players.get_mut(&0).expect("shooter").ping_ms = ping_ms;
        host.sync_client_sparse_interp_delays(0, &interest_state);

        let far_delay = host.sparse_interp_delay_ms(0, 1);
        assert!(
            (95..=105).contains(&far_delay),
            "distant throttled player should have ~100 ms sparse delay, got {far_delay}"
        );
        assert_eq!(
            host.sparse_interp_delay_ms(0, 2),
            0,
            "close unthrottled player must keep zero extra delay"
        );

        let eye = Vec3::new(0.0, 0.0, 40.0);
        let shot = HitscanShot {
            damage: 20,
            range: BULLET_RANGE,
            falloff: false,
            headshot_bonus: false,
            antilag: true,
            cause: DamageCause::default(),
        };

        // Firing at the ping-only rewound position misses the distant target because the client
        // rendered it `far_delay` (~100 ms = 32 u) further back.
        let far_ping_only_y = -640.0 + 320.0 * ((now - ping_ms) as f32 / 1000.0);
        let dir_ping_only = (Vec3::new(3200.0, far_ping_only_y, 20.0) - eye).normalize();
        host.apply_hitscan_shot(0, 0, eye, dir_ping_only, shot, now, &world);
        assert_eq!(
            host.player_health(1),
            Some(100),
            "ping-only aim must miss the distant target rewound by ping + sparse delay"
        );

        // Firing where the shooter rendered the distant target (`now - ping - far_delay`) hits.
        let far_rendered_y = -640.0 + 320.0 * ((now - ping_ms - far_delay) as f32 / 1000.0);
        let dir_rendered = (Vec3::new(3200.0, far_rendered_y, 20.0) - eye).normalize();
        host.apply_hitscan_shot(0, 0, eye, dir_rendered, shot, now, &world);
        assert_eq!(
            host.player_health(1),
            Some(80),
            "shot aimed at `now - ping - sparse_delay` must hit distant throttled target"
        );

        // Close unthrottled target keeps zero extra delay: extra-delayed aim misses, ping hits.
        let close_extra_y = 160.0 - 320.0 * ((now - ping_ms - 100 - 3000) as f32 / 1000.0);
        let dir_close_extra = (Vec3::new(400.0, close_extra_y, 20.0) - eye).normalize();
        host.apply_hitscan_shot(0, 0, eye, dir_close_extra, shot, now, &world);
        assert_eq!(
            host.player_health(2),
            Some(100),
            "close target must not receive extra sparse interpolation rewind"
        );

        let close_ping_y = 160.0 - 320.0 * ((now - ping_ms - 3000) as f32 / 1000.0);
        let dir_close_ping = (Vec3::new(400.0, close_ping_y, 20.0) - eye).normalize();
        host.apply_hitscan_shot(0, 0, eye, dir_close_ping, shot, now, &world);
        assert_eq!(
            host.player_health(2),
            Some(80),
            "close target must hit at exact ping-only rewind"
        );

        // Even a 0 ms ping (LAN) shooter still rewinds a distant throttled target by `far_delay`.
        {
            let shooter = host.players.get_mut(&0).expect("shooter");
            shooter.ping_ms = 0;
            shooter.last_cmd_time = now;
        }
        let far_lan_y = -640.0 + 320.0 * ((now - far_delay) as f32 / 1000.0);
        let dir_lan = (Vec3::new(3200.0, far_lan_y, 20.0) - eye).normalize();
        host.apply_hitscan_shot(0, 0, eye, dir_lan, shot, now, &world);
        assert_eq!(
            host.player_health(1),
            Some(60),
            "0-ping shooter must still rewind distant throttled target by sparse delay"
        );
    }

    #[test]
    fn distant_throttled_moving_vehicle_and_occupant_rewind_with_sparse_delay() {
        let world = IbspCollisionWorld::empty();
        let mut host = NativeVehicleGameHost::new();
        host.players.insert(
            0,
            make_foot_player(0, Vec3::ZERO, Vec3::ZERO, EntityTeam::Axis),
        );
        let spawns = parse_vehicle_spawns(
            r#"{
                "classname" "vehicle_spawn"
                "vehicle_type" "transport_truck"
                "team" "allies"
                "origin" "3200 -1600 0"
                "angle" "90"
            }"#,
        );
        let truck = ServerVehicle::from_spawn(VEHICLE_ENTITY_BASE, spawns[0].clone(), 0);
        host.vehicles.push(truck);

        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(0.0, 0.0, 50.0),
            chase_camera: None,
            velocity: Vec3::ZERO,
            team: EntityTeam::Axis,
            view_distance: 6000.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let baselines = BTreeMap::new();
        let mut grid = SpatialGrid::default();
        let mut interest_state = ClientInterestState::new();
        let mut prev_snap: Option<Snapshot> = None;

        for tick in 1..=80_i32 {
            let t = tick * 50;
            let y = -1600.0 + 400.0 * (t as f32 / 1000.0);
            host.vehicles[0].move_state.origin = Vec3::new(3200.0, y, 0.0);
            host.vehicles[0].move_state.velocity = Vec3::new(0.0, 400.0, 0.0);
            host.vehicles[0].move_state.command_time = t;
            host.vehicles[0].record_antilag_sample(t);
            host.last_frame_time = t;

            let tracked = host.tracked_entities(t);
            grid.rebuild(&tracked);
            let budget = DynamicMtuBudget {
                old_snap: prev_snap.as_ref(),
                baselines: &baselines,
                profile: ProtocolProfile::EtGoldNative,
                remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - 128,
                max_entities: usize::MAX,
            };
            let assembled = select_entities_with_dynamic_mtu(
                &world,
                &grid,
                &tracked,
                &observer,
                &mut interest_state,
                &budget,
            );
            prev_snap = Some(Snapshot {
                server_time: t,
                message_num: tick,
                delta_num: -1,
                snap_flags: 0,
                area_mask: InlineAreaMask::from_slice(&[0]),
                player_state: PlayerState::default(),
                entities: assembled.entities,
                server_command_num: 0,
                valid: true,
            });
        }

        let now = 4_000;
        let ping_ms = 100;
        host.players.get_mut(&0).expect("shooter").ping_ms = ping_ms;
        host.sync_client_sparse_interp_delays(0, &interest_state);

        let veh_delay = host.sparse_interp_delay_ms(0, VEHICLE_ENTITY_BASE);
        assert!(
            (95..=105).contains(&veh_delay),
            "distant throttled vehicle should have ~100 ms sparse delay, got {veh_delay}"
        );

        let eye = Vec3::new(0.0, 0.0, 50.0);
        let hp_before = host.vehicles[0].health;
        // Aim at the rear tail of the hull as rendered at `now - ping - veh_delay`:
        // truck hull half-length along Y (yaw 90) is 140 u, so `y_rendered - 120` sits inside the
        // rendered hull while lying behind the ping-only hull (`400 u/s * 0.1 s = 40 u` ahead).
        let y_rendered = -1600.0 + 400.0 * ((now - ping_ms - veh_delay) as f32 / 1000.0);
        let rear_tail = Vec3::new(3200.0, y_rendered - 120.0, 50.0);
        let dir_rear = (rear_tail - eye).normalize();
        host.apply_hitscan_ray(0, 0, eye, dir_rear, 40, now, &world);
        assert_eq!(
            host.vehicles[0].health,
            hp_before - 20,
            "hitscan aimed at rendered distant vehicle tail must register damage"
        );

        // Clearing sparse delays (Classic / unthrottled behavior) makes the same tail shot miss.
        host.set_client_sparse_interp_delays(0, &[]);
        host.apply_hitscan_ray(0, 0, eye, dir_rear, 40, now, &world);
        assert_eq!(
            host.vehicles[0].health,
            hp_before - 20,
            "without sparse delay, ping-only rewind must not hit the extra-delayed tail"
        );

        // Exposed seated passenger rewinds using the parent vehicle's sparse delay.
        let mut passenger = make_foot_player(3, Vec3::ZERO, Vec3::ZERO, EntityTeam::Allies);
        passenger.seat = Some(PlayerVehicleSeat {
            vehicle_entity_num: VEHICLE_ENTITY_BASE,
            seat_index: 1,
        });
        host.players.insert(3, passenger);
        host.vehicles[0].occupants[1] = Some(3);
        host.vehicles[0].antilag_history.clear();
        for tick in 1..=10_i32 {
            let t = 4_000 + tick * 50;
            let y = 400.0 * ((t - 4_000) as f32 / 1000.0);
            host.vehicles[0].move_state.origin = Vec3::new(3200.0, y, 0.0);
            host.vehicles[0].move_state.velocity = Vec3::new(0.0, 400.0, 0.0);
            host.vehicles[0].move_state.command_time = t;
            host.sync_vehicle_occupants(0);
            host.vehicles[0].record_antilag_sample(t);
        }
        let occ_now = 4_500;
        host.last_frame_time = occ_now;
        host.set_client_sparse_interp_delays(0, &[(VEHICLE_ENTITY_BASE, 100)]);
        // Rendered passenger origin at `occ_now - ping(100) - sparse(100) = 4_300`.
        let occ_rendered = rewound_vehicle_occupant_origin(
            &host.vehicles[0],
            3,
            1,
            occ_now,
            occ_now - 200,
            200,
        )
        .expect("occupant sample at 4300");
        let occ_ping_only = rewound_vehicle_occupant_origin(
            &host.vehicles[0],
            3,
            1,
            occ_now,
            occ_now - 100,
            100,
        )
        .expect("occupant sample at 4400");

        let dir_occ_ping = (occ_ping_only + Vec3::new(0.0, 0.0, 20.0) - eye).normalize();
        host.apply_hitscan_ray(0, 0, eye, dir_occ_ping, 20, occ_now, &world);
        assert_eq!(
            host.player_health(3),
            Some(100),
            "ping-only aim must miss exposed passenger on sparsely delayed vehicle"
        );

        let dir_occ_rendered = (occ_rendered + Vec3::new(0.0, 0.0, 20.0) - eye).normalize();
        host.apply_hitscan_ray(0, 0, eye, dir_occ_rendered, 20, occ_now, &world);
        assert_eq!(
            host.player_health(3),
            Some(80),
            "rendered aim must hit exposed passenger rewound by vehicle ping + sparse delay"
        );
    }

    #[test]
    fn sparse_interp_antilag_clamps_extreme_values_safely() {
        let mut host = NativeVehicleGameHost::new();
        host.players.insert(
            0,
            make_foot_player(0, Vec3::ZERO, Vec3::ZERO, EntityTeam::Axis),
        );

        // Negative and extreme values are clamped strictly to `[0, MAX_SPARSE_INTERP_DELAY_MS]`.
        host.set_client_sparse_interp_delays(0, &[(1, -50), (2, 0), (3, 99_999)]);
        assert_eq!(host.sparse_interp_delay_ms(0, 1), 0);
        assert_eq!(host.sparse_interp_delay_ms(0, 2), 0);
        assert_eq!(
            host.sparse_interp_delay_ms(0, 3),
            ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS
        );

        // Total rewind is strictly bounded to `MAX_ANTILAG_REWIND_MS + MAX_SPARSE_INTERP_DELAY_MS`.
        let max_total = MAX_ANTILAG_REWIND_MS + ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS;
        assert_eq!(
            host.target_antilag_rewind(0, 3, 10_000, 1_000),
            (max_total, 1_000 - max_total)
        );
        // Unthrottled close target remains bounded to `MAX_ANTILAG_REWIND_MS` (250 ms).
        assert_eq!(
            host.target_antilag_rewind(0, 2, 10_000, 1_000),
            (MAX_ANTILAG_REWIND_MS, 1_000 - MAX_ANTILAG_REWIND_MS)
        );
        // Negative ping never rewinds into the future.
        assert_eq!(host.target_antilag_rewind(0, 2, -500, 1_000), (0, 1_000));

        // Cleanup helpers remove both viewer and target entries.
        host.clear_client_sparse_interp_delays(3);
        assert_eq!(host.sparse_interp_delay_ms(0, 3), 0);
        assert!(!host.shooter_has_sparse_interp_delays(0));

        host.set_client_sparse_interp_delays(0, &[(5, 100)]);
        host.clear_all_sparse_interp_delays();
        assert_eq!(host.sparse_interp_delay_ms(0, 5), 0);
    }
}
