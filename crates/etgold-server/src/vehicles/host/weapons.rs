use std::sync::Arc;

use etgold_physics::bg_classes::{
    WP_AMMO, WP_MEDIC_SYRINGE, WP_MEDKIT, WP_MOBILE_BROWNING, WP_MOBILE_MG42, WP_PANZERFAUST,
    WP_SATCHEL_DET,
};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, EV_FIRE_WEAPON, EntityFlags, MASK_SHOT, PmFlags, VehicleDefId,
    angle_vectors, snap_vector, vehicle_cannon_muzzle_with_spec, vehicle_top_mg_muzzle_with_spec,
    vehicle_world_bounds_with_spec, weapon_entry,
};
use glam::Vec3;

use super::NativeVehicleGameHost;
use crate::game_abi::HostCombatEvent;
use crate::interest::EntityTeam;
use crate::vehicles::combat::{DamageCause, FiredShot};
use crate::vehicles::ordnance::{
    self, Launch, LiveOrdnance, OrdnanceKind, OrdnanceSpec, PW_INVULNERABLE, PackKind, Path,
    TANK_SHELL_SPEED, means_of_death as mods, ordnance_spec,
};
use crate::vehicles::player::{
    BULLET_RANGE, BulletWeapon, HitscanShot, PASSENGER_WEAPON_INTERVAL_MS, WP_BINOCULARS,
    WP_PLIERS, bullet_weapon_params, clamp_i16, hitscan_player_damage, weapon_slot,
};
use crate::vehicles::vehicle_state::{
    VEHICLE_WEAPON_MAX_RANGE, VehicleSoundEvent, VehicleSoundKind, ray_aabb_distance,
};

impl NativeVehicleGameHost {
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
        self.vehicles[vehicle_idx].cannon_fired_this_tick = true;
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
        let shell_speed = if self.vehicles[vehicle_idx].def_id == VehicleDefId::TANK {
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
        self.vehicles[vehicle_idx].mg_fired_this_tick = true;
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
        p.fired_since_spawn = true;
        p.wire_ps.powerups[PW_INVULNERABLE] = 0;
        p.push_entity_event(EV_FIRE_WEAPON, 0);
        let aim_spread = p.pm_ps.aim_spread_scale;
        let Some(dir) = self.bullet_direction(weapon, bw, aim_angles, aim_spread, false, false)
        else {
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
        let (rewind_ms, antilag_time) = self.shooter_antilag_target(shooter_client, level_time);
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
        if rewind_ms > 0 {
            for (idx, v) in self.vehicles.iter().enumerate() {
                if v.entity_num == pass_ent || v.dormant {
                    continue;
                }
                let (bmin, bmax) = v.sample_antilag_at(level_time, antilag_time).map_or_else(
                    || vehicle_world_bounds_with_spec(&v.move_state, &v.spec),
                    |s| s.hull_bounds,
                );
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

        let mut hit_player: Option<(i32, f32, bool)> = None;
        for (&cid, player) in &self.players {
            if cid == shooter_client || player.health <= 0 {
                continue;
            }
            if shooter_team != EntityTeam::Neutral && player.team == shooter_team {
                continue;
            }
            let mut target_origin = player.wire_ps.origin;
            let mut allow_past_own_truck_hull: Option<i32> = None;
            if let Some(seat) = player.seat
                && let Some(v) = self.vehicle_by_entity(seat.vehicle_entity_num)
            {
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
                if rewind_ms > 0
                    && let Some(sample) = v.sample_antilag_at(level_time, antilag_time)
                    && let Some(&(_, _, rewound)) = sample
                        .exposed_occupants_slice()
                        .iter()
                        .find(|&&(occ, sidx, _)| occ == cid && sidx == seat.seat_index)
                {
                    target_origin = rewound;
                }
            }

            let effective_max_t = match (allow_past_own_truck_hull, closest_veh_hit) {
                (Some(truck_ent), Some((_, hit_ent, _))) if hit_ent == truck_ent => world_max_t,
                _ => solid_max_t,
            };

            let to_body = (target_origin + Vec3::new(0.0, 0.0, 24.0)) - origin;
            let along = to_body.dot(dir);
            if along <= 0.0 || along > effective_max_t {
                continue;
            }
            let body_perp_sq = (to_body - dir * along).length_squared();
            let to_head = (target_origin + Vec3::new(0.0, 0.0, 48.0)) - origin;
            let head_along = to_head.dot(dir);
            let head_hit = head_along > 0.0
                && head_along <= effective_max_t
                && (to_head - dir * head_along).length_squared() <= 14.0 * 14.0;
            if (body_perp_sq <= 28.0 * 28.0 || head_hit)
                && hit_player.is_none_or(|(_, best, _)| along < best)
            {
                hit_player = Some((cid, along, head_hit));
            }
        }

        if let Some((victim, along, headshot)) = hit_player {
            let damage = hitscan_player_damage(shot, along, headshot);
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
                headshot: headshot && shot.headshot_bonus,
                ..shot.cause
            };
            let _ = self.damage_player(
                victim,
                shooter_client,
                damage,
                cause,
                Some(origin),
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

        // Light weapons can still damage enemy soft-skinned vehicles (`bullet > 0.0`), while
        // built-in Transport Truck keeps its exact `damage / 2` formula.
        if let Some((hit_idx, hit_ent, _)) = closest_veh_hit
            && !self.is_friendly_vehicle(hit_idx, shooter_team)
        {
            let v = &self.vehicles[hit_idx];
            let hull_dmg = if v.def_id == VehicleDefId::TRANSPORT_TRUCK {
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

    #[allow(clippy::too_many_arguments)]
    fn bullet_direction(
        &mut self,
        weapon: i32,
        bw: BulletWeapon,
        angles: Vec3,
        aim_spread: i32,
        airborne: bool,
        braced: bool,
    ) -> Option<Vec3> {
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
        let Some((eye, angles, aim_spread, airborne, braced)) =
            self.players.get(&client_num).map(|p| {
                (
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    p.pm_ps.view_angles,
                    p.pm_ps.aim_spread_scale,
                    p.pm_ps.ground_entity_num == ENTITYNUM_NONE,
                    p.pm_ps.pm_flags.contains(PmFlags::DUCKED)
                        || p.pm_ps.eflags.contains(EntityFlags::PRONE),
                )
            })
        else {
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
            WP_PLIERS => return self.pliers_charge_work(client_num, level_time),
            WP_BINOCULARS => return,
            _ => {}
        }
        if let Some(spec) = ordnance_spec(weapon) {
            self.launch_ordnance(client_num, spec, shot.fuse_ms, level_time, world);
            return;
        }

        let Some(bw) = bullet_weapon_params(weapon) else {
            return;
        };
        let Some(dir) = self.bullet_direction(weapon, bw, angles, aim_spread, airborne, braced)
        else {
            return;
        };
        let shot = HitscanShot::for_bullet_weapon(weapon, bw);
        self.apply_hitscan_shot(client_num, client_num, eye, dir, shot, level_time, world);
    }
}
