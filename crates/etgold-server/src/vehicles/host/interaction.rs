/// Dropped weapons: `G_DropWeapon`, `TossWeapons`, Activate pickup / swap (`Pickup_Weapon`).
mod weapon_drops;

use etgold_net::{PlayerVehicleSeat, encode_player_vehicle_seat};
use etgold_physics::weapon::{ANIM_TOGGLEBIT, WEAP_ALTSWITCHFROM, WEAP_ALTSWITCHTO};
use etgold_physics::{
    CONTENTS_LAVA, CONTENTS_SLIME, CollisionWorld, ENTITYNUM_WORLD, MASK_PLAYERSOLID, MASK_WATER,
    SeatRole, angle_vectors, find_clear_exit_origin_with_spec, normalize_deg_360,
    shortest_deg_delta, vehicle_seat_world_transform_with_spec,
};
use etgold_physics::{EntityFlags, WeaponState};
use glam::Vec3;

use super::NativeVehicleGameHost;
use super::xp_stats::SK_HEAVY_WEAPONS;
use crate::vehicles::combat::DamageCause;
use crate::vehicles::ordnance::means_of_death as mods;
use crate::vehicles::player::{
    HINT_ACTIVATE, HINT_BUILD, HINT_NONE, NativePlayer, PC_ENGINEER, WP_PLIERS,
    compute_delta_angles,
};
use crate::vehicles::vehicle_state::{
    ServerVehicle, VEHICLE_ENTER_RADIUS, VEHICLE_ENTER_REACH, VEHICLE_REPAIR_HP_PER_SEC,
    VEHICLE_REPAIR_RADIUS, VEHICLE_REPAIR_REACH, VehicleSoundEvent, VehicleSoundKind,
    ceiling_checked_exit_fallback, hull_closest_point, hull_point_visible,
};

/// `constructibleStats.chargebarreq` of the hull repair: the `func_constructible` default (1).
const VEHICLE_REPAIR_CHARGE_BAR_REQ: f32 = 1.0;

struct SeatAimLimits {
    pitch_min: f32,
    pitch_max: f32,
    yaw_limits: Option<(f32, f32)>,
    base_yaw: f32,
}

fn seat_aim_limits(vehicle: &ServerVehicle, seat_idx: u8) -> Option<SeatAimLimits> {
    let s = vehicle.spec.seats.get(usize::from(seat_idx))?;
    Some(SeatAimLimits {
        pitch_min: s.pitch_min_deg,
        pitch_max: s.pitch_max_deg,
        yaw_limits: s.yaw_min_deg.zip(s.yaw_max_deg),
        base_yaw: vehicle
            .spec
            .seat_yaw_reference_deg(&vehicle.move_state, seat_idx),
    })
}

// Seated commands bypass infantry pmove. Its zoom flag and switch/reload animation
// would otherwise stay latched and make cgame reject weapalt indefinitely.
fn stop_infantry_zoom(player: &mut NativePlayer) {
    let pm = &mut player.pm_ps;
    let wire = &mut player.wire_ps;
    pm.eflags.remove(EntityFlags::ZOOMING);
    wire.e_flags &= !(EntityFlags::ZOOMING.bits() as i32);
    if matches!(
        pm.weap_anim & !ANIM_TOGGLEBIT,
        WEAP_ALTSWITCHFROM | WEAP_ALTSWITCHTO
    ) || pm.weaponstate == WeaponState::Reloading as i32
    {
        pm.weap_anim = (pm.weap_anim & ANIM_TOGGLEBIT) ^ ANIM_TOGGLEBIT; // WEAP_IDLE1
        pm.weaponstate = WeaponState::Ready as i32;
        pm.next_weapon = pm.weapon;
        pm.weapon_time = 0;
        pm.weapon_delay = 0;
        wire.weap_anim = pm.weap_anim;
        wire.weaponstate = pm.weaponstate;
        wire.next_weapon = pm.next_weapon;
        wire.weapon_time = 0;
        wire.weapon_delay = 0;
    }
}

fn apply_seat_aim_limits_and_sync(player: &mut NativePlayer, limits: Option<SeatAimLimits>) {
    let Some(limits) = limits else {
        return;
    };
    let mut target = player.last_aim_angles;
    let mut changed = false;
    let clamped_pitch = target.x.clamp(limits.pitch_min, limits.pitch_max);
    if (clamped_pitch - target.x).abs() > 1e-3 {
        target.x = clamped_pitch;
        changed = true;
    }
    if let Some((lo, hi)) = limits.yaw_limits {
        let rel = shortest_deg_delta(limits.base_yaw, target.y);
        if rel < lo || rel > hi {
            target.y = normalize_deg_360(limits.base_yaw + rel.clamp(lo, hi));
            changed = true;
        }
    }
    if changed {
        let (delta_wire, delta_deg) = compute_delta_angles(target, player.last_raw_cmd_angles);
        player.pm_ps.delta_angles = delta_deg;
        player.wire_ps.delta_angles = delta_wire;
        player.wire_ps.viewangles = target;
        player.last_aim_angles = target;
    }
}

impl NativeVehicleGameHost {
    fn nearest_available_seat(
        &self,
        client_num: i32,
        world: &dyn CollisionWorld,
    ) -> Option<(usize, u8)> {
        let (origin, viewheight, team, already_seated, alive) = {
            let p = self.players.get(&client_num)?;
            (
                p.pm_ps.origin,
                p.wire_ps.viewheight,
                p.team,
                p.seat.is_some(),
                p.health > 0,
            )
        };
        if already_seated || !alive {
            return None;
        }
        let player_eye = origin + Vec3::new(0.0, 0.0, viewheight as f32);

        let mut best: Option<(usize, f32, u8)> = None;
        for (idx, vehicle) in self.vehicles.iter().enumerate() {
            if !self.can_team_enter_vehicle(vehicle, team) {
                continue;
            }
            let Some(seat_idx) = vehicle.first_free_seat() else {
                continue;
            };
            let hull_radius = vehicle
                .spec
                .hull_mins
                .abs()
                .max(vehicle.spec.hull_maxs.abs())
                .length();
            let max_center = VEHICLE_ENTER_RADIUS.max(VEHICLE_ENTER_REACH + hull_radius);
            if vehicle.move_state.origin.distance_squared(origin) > max_center * max_center {
                continue;
            }
            let Some(surface) = hull_closest_point(vehicle, origin) else {
                continue;
            };
            let dist = surface.distance(origin);
            let centre_dist = vehicle.move_state.origin.distance(origin);
            if dist > VEHICLE_ENTER_REACH && centre_dist > VEHICLE_ENTER_RADIUS {
                continue;
            }
            let eye_surface = hull_closest_point(vehicle, player_eye).unwrap_or(surface);
            if !hull_point_visible(world, player_eye, eye_surface, vehicle.entity_num) {
                continue;
            }
            if best.is_none_or(|(_, best_d, _)| dist < best_d) {
                best = Some((idx, dist, seat_idx));
            }
        }

        best.map(|(idx, _, seat)| (idx, seat))
    }

    pub fn try_enter_nearest_vehicle(
        &mut self,
        client_num: i32,
        world: &dyn CollisionWorld,
    ) -> Option<PlayerVehicleSeat> {
        let (v_idx, seat_idx) = self.nearest_available_seat(client_num, world)?;
        let vehicle = &mut self.vehicles[v_idx];
        vehicle.occupants[usize::from(seat_idx)] = Some(client_num);
        if seat_idx == 0 {
            vehicle.last_driver = None;
        }
        let binding = PlayerVehicleSeat {
            vehicle_entity_num: vehicle.entity_num,
            seat_index: seat_idx,
        };
        let pose =
            vehicle_seat_world_transform_with_spec(&vehicle.move_state, &vehicle.spec, seat_idx);
        let is_gunner = vehicle
            .spec
            .seats
            .get(usize::from(seat_idx))
            .is_some_and(|s| s.role == SeatRole::Gunner);
        let top_mg_heat = if is_gunner {
            vehicle.top_mg_heat.round() as i32
        } else {
            0
        };
        let seat_limits = seat_aim_limits(vehicle, seat_idx);
        let velocity = vehicle.move_state.velocity;

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = Some(binding);
            if let Some(pose) = pose {
                player.pm_ps.origin = pose.origin;
                player.pm_ps.velocity = velocity;
                player.wire_ps.origin = pose.origin;
                player.wire_ps.velocity = velocity;
            }
            stop_infantry_zoom(player);
            apply_seat_aim_limits_and_sync(player, seat_limits);
            player.pm_ps.bob_cycle = 0;
            player.wire_ps.bob_cycle = 0;
            player.wire_ps.cur_weap_heat = top_mg_heat;
            encode_player_vehicle_seat(&mut player.wire_ps, Some(binding));
        }
        self.solid_cache.invalidate();

        Some(binding)
    }

    pub fn exit_vehicle(&mut self, client_num: i32, world: &dyn CollisionWorld) -> bool {
        let Some(binding) = self.players.get(&client_num).and_then(|p| p.seat) else {
            return false;
        };
        let Some(v_idx) = self.vehicle_index(binding.vehicle_entity_num) else {
            if let Some(player) = self.players.get_mut(&client_num) {
                player.seat = None;
                player.wire_ps.cur_weap_heat = 0;
                encode_player_vehicle_seat(&mut player.wire_ps, None);
            }
            return false;
        };

        let last_frame_time = self.last_frame_time;
        let vehicle = &mut self.vehicles[v_idx];
        let exit_pos = find_clear_exit_origin_with_spec(
            &vehicle.move_state,
            &vehicle.spec,
            binding.seat_index,
            world,
            vehicle.entity_num,
        )
        .unwrap_or_else(|| ceiling_checked_exit_fallback(vehicle, binding.seat_index, world));

        if let Some(slot) = vehicle.occupants.get_mut(usize::from(binding.seat_index))
            && *slot == Some(client_num)
        {
            *slot = None;
        }
        if binding.seat_index == 0 {
            vehicle.last_driver = None;
            vehicle.move_state.command_time = last_frame_time;
        }

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = None;
            player.pm_ps.origin = exit_pos;
            player.pm_ps.velocity = Vec3::ZERO;
            player.wire_ps.origin = exit_pos;
            player.wire_ps.velocity = Vec3::ZERO;
            player.wire_ps.cur_weap_heat = 0;
            encode_player_vehicle_seat(&mut player.wire_ps, None);
        }
        self.solid_cache.invalidate();
        true
    }

    pub fn switch_seat(&mut self, client_num: i32, requested_seat: Option<u8>) -> Option<u8> {
        let binding = self.players.get(&client_num)?.seat?;
        let last_frame_time = self.last_frame_time;
        let vehicle = self.vehicle_by_entity_mut(binding.vehicle_entity_num)?;
        if vehicle.is_destroyed() {
            return None;
        }
        let count = vehicle.seat_count();
        let target_seat = if let Some(req) = requested_seat {
            let idx = usize::from(req);
            if idx < count && vehicle.occupants[idx].is_none() {
                Some(req)
            } else {
                None
            }
        } else {
            (1..count).find_map(|offset| {
                let candidate = (usize::from(binding.seat_index) + offset) % count;
                vehicle.occupants[candidate]
                    .is_none()
                    .then_some(candidate as u8)
            })
        }?;

        vehicle.occupants[usize::from(binding.seat_index)] = None;
        vehicle.occupants[usize::from(target_seat)] = Some(client_num);
        if binding.seat_index == 0 {
            vehicle.last_driver = None;
            vehicle.move_state.command_time = last_frame_time;
        } else if target_seat == 0 {
            vehicle.last_driver = None;
        }
        let new_binding = PlayerVehicleSeat {
            vehicle_entity_num: vehicle.entity_num,
            seat_index: target_seat,
        };
        let pose =
            vehicle_seat_world_transform_with_spec(&vehicle.move_state, &vehicle.spec, target_seat);
        let is_gunner = vehicle
            .spec
            .seats
            .get(usize::from(target_seat))
            .is_some_and(|s| s.role == SeatRole::Gunner);
        let top_mg_heat = if is_gunner {
            vehicle.top_mg_heat.round() as i32
        } else {
            0
        };

        let seat_limits = seat_aim_limits(vehicle, target_seat);

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = Some(new_binding);
            if let Some(pose) = pose {
                player.pm_ps.origin = pose.origin;
                player.wire_ps.origin = pose.origin;
            }
            stop_infantry_zoom(player);
            apply_seat_aim_limits_and_sync(player, seat_limits);
            player.pm_ps.bob_cycle = 0;
            player.wire_ps.bob_cycle = 0;
            player.wire_ps.cur_weap_heat = top_mg_heat;
            encode_player_vehicle_seat(&mut player.wire_ps, Some(new_binding));
        }
        Some(target_seat)
    }

    /// Instantly destroys a vehicle that has entered water, slime, or lava.
    pub(in crate::vehicles) fn check_vehicle_water_destruction(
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
        let origin = v.move_state.origin;
        let ent_num = v.entity_num;
        let z_low = v.spec.hull_mins.z + 12.0;
        let z_mid = (v.spec.hull_mins.z + v.spec.hull_maxs.z) * 0.5;
        let mask = if v.spec.class.can_float() {
            CONTENTS_LAVA | CONTENTS_SLIME
        } else {
            MASK_WATER
        };
        let in_water = [z_low, z_mid].into_iter().any(|dz| {
            let probe = Vec3::new(origin.x, origin.y, origin.z + dz);
            (world.point_contents_world_and_entities(probe, ent_num) & mask) != 0
        });
        if !in_water {
            return false;
        }
        let lethal = v.health.max(1);
        self.damage_vehicle(ent_num, lethal, level_time, world)
    }

    pub fn damage_vehicle(
        &mut self,
        vehicle_entity_num: i32,
        damage: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        self.damage_vehicle_by(
            ENTITYNUM_WORLD,
            vehicle_entity_num,
            damage,
            level_time,
            world,
        )
    }

    pub(in crate::vehicles) fn damage_vehicle_by(
        &mut self,
        attacker: i32,
        vehicle_entity_num: i32,
        damage: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        if damage <= 0 {
            return false;
        }
        let Some(v_idx) = self.vehicle_index(vehicle_entity_num) else {
            return false;
        };
        if self.vehicles[v_idx].is_destroyed() {
            return false;
        }
        self.vehicles[v_idx].health = (self.vehicles[v_idx].health - damage).max(0);
        if self.vehicles[v_idx].health > 0 {
            return false;
        }

        self.vehicles[v_idx].move_state.destroyed = true;
        self.vehicles[v_idx].last_driver = None;
        self.vehicles[v_idx].respawn_at_ms =
            level_time.saturating_add(self.vehicles[v_idx].spawn.respawn_ms);
        let origin = self.vehicles[v_idx].move_state.origin;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num,
            kind: VehicleSoundKind::Explosion,
            origin,
            server_time_ms: level_time,
        });

        let ejected: Vec<i32> = self.vehicles[v_idx]
            .occupants
            .iter()
            .flatten()
            .copied()
            .collect();
        let vehicle_team = self.vehicles[v_idx].team;
        let had_enemy_occupant = self.players.get(&attacker).is_some_and(|a| {
            !a.spectator
                && (vehicle_team.is_enemy_of(a.team)
                    || ejected.iter().any(|occ| {
                        self.players
                            .get(occ)
                            .is_some_and(|op| op.team.is_enemy_of(a.team))
                    }))
        });
        if had_enemy_occupant {
            self.add_skill_points(
                attacker,
                SK_HEAVY_WEAPONS,
                5.0,
                "destroying an enemy vehicle",
            );
        }
        for occ in ejected {
            self.exit_vehicle(occ, world);
            let _ = self.damage_player(
                occ,
                attacker,
                50,
                DamageCause::new(mods::MOD_EXPLOSIVE, 0),
                Some(origin),
                level_time,
                world,
            );
        }
        true
    }

    pub fn repair_nearest_vehicle(
        &mut self,
        client_num: i32,
        dt_secs: f32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> Option<i32> {
        let (origin, viewheight, team, player_class, seated, alive) = {
            let p = self.players.get(&client_num)?;
            (
                p.pm_ps.origin,
                p.wire_ps.viewheight,
                p.team,
                p.player_class,
                p.seat.is_some(),
                p.health > 0,
            )
        };
        if seated || !alive || dt_secs <= 0.0 || player_class != PC_ENGINEER {
            return None;
        }
        let player_eye = origin + Vec3::new(0.0, 0.0, viewheight as f32);

        let mut best_idx = None;
        let mut best_dist = VEHICLE_REPAIR_REACH;
        for (idx, v) in self.vehicles.iter().enumerate() {
            if v.is_destroyed() || !self.can_team_enter_vehicle(v, team) {
                continue;
            }
            if v.health >= v.spec.max_health {
                continue;
            }
            let Some(surface) = hull_closest_point(v, origin) else {
                continue;
            };
            let d = surface.distance(origin);
            if d > best_dist {
                continue;
            }
            let eye_surface = hull_closest_point(v, player_eye).unwrap_or(surface);
            if !hull_point_visible(world, player_eye, eye_surface, v.entity_num) {
                continue;
            }
            best_dist = d;
            best_idx = Some(idx);
        }

        let idx = best_idx?;
        // ET repairs a disabled tank through a `func_constructible` (`TryConstructing`), paid
        // from the engineer charge bar by `ReadyToConstruct`. The hull repair is charged the
        // same way: a full 0 -> max_health repair costs `chargebarreq` (stock default 1) bars,
        // and an empty bar stops the repair.
        let repair_hp = VEHICLE_REPAIR_HP_PER_SEC * dt_secs;
        let max_hp = self.vehicles[idx].spec.max_health.max(1);
        let cost_ms = VEHICLE_REPAIR_CHARGE_BAR_REQ
            * self.pmove_config.charge_times.engineer as f32
            * repair_hp
            / max_hp as f32;
        if !self.ready_to_construct(client_num, cost_ms, level_time) {
            return None;
        }
        let v = &mut self.vehicles[idx];
        v.repair_remainder += repair_hp;
        let whole = v.repair_remainder.floor() as i32;
        let mut new_health = v.health;
        let mut repaired = 0;
        if whole > 0 {
            v.repair_remainder -= whole as f32;
            let before = v.health;
            v.health = (v.health + whole).min(max_hp);
            repaired = v.health.saturating_sub(before);
            new_health = v.health;
            self.sound_events.push(VehicleSoundEvent {
                vehicle_entity_num: v.entity_num,
                kind: VehicleSoundKind::Repair,
                origin: v.move_state.origin,
                server_time_ms: level_time,
            });
        }
        if repaired > 0 {
            self.record_vehicle_repair(client_num, repaired, new_health >= max_hp);
        }
        Some(new_health)
    }

    pub(super) fn update_player_cursor_hint(
        &mut self,
        client_num: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((origin, eye, angles, team, player_class, weapon, eligible)) =
            self.players.get(&client_num).map(|p| {
                let origin = p.wire_ps.origin;
                let eye = origin + Vec3::new(0.0, 0.0, p.wire_ps.viewheight as f32);
                let eligible = !p.spectator && p.health > 0 && p.seat.is_none();
                (
                    origin,
                    eye,
                    p.wire_ps.viewangles,
                    p.team,
                    p.player_class,
                    p.wire_ps.weapon,
                    eligible,
                )
            })
        else {
            return;
        };

        let mut hint = HINT_NONE;
        let mut hint_val = 0;
        if eligible && eye.is_finite() && angles.is_finite() {
            let can_repair_any = player_class == PC_ENGINEER
                && weapon == WP_PLIERS
                && self.vehicles.iter().any(|v| {
                    if v.is_destroyed()
                        || v.health >= v.spec.max_health
                        || !self.can_team_enter_vehicle(v, team)
                    {
                        return false;
                    }
                    let hull_radius = v.spec.hull_mins.abs().max(v.spec.hull_maxs.abs()).length();
                    let max_center = VEHICLE_REPAIR_RADIUS
                        .max(VEHICLE_REPAIR_REACH + hull_radius)
                        .max(VEHICLE_ENTER_RADIUS + hull_radius);
                    origin.distance_squared(v.move_state.origin) <= max_center * max_center
                });
            if can_repair_any {
                let (forward, _, _) = angle_vectors(angles);
                let end = eye + forward * VEHICLE_ENTER_RADIUS;
                let tr = world.trace_world_and_entities(
                    eye,
                    end,
                    Vec3::ZERO,
                    Vec3::ZERO,
                    client_num,
                    MASK_PLAYERSOLID,
                    false,
                );
                if tr.fraction < 1.0
                    && let Some(v_idx) = self.vehicle_index(tr.entity_num)
                {
                    let v = &self.vehicles[v_idx];
                    let hull_dist =
                        hull_closest_point(v, origin).map_or(f32::INFINITY, |p| p.distance(origin));
                    let center_dist = origin.distance(v.move_state.origin);
                    let within_repair =
                        hull_dist <= VEHICLE_REPAIR_REACH || center_dist <= VEHICLE_REPAIR_RADIUS;

                    if !v.is_destroyed()
                        && v.health < v.spec.max_health
                        && self.can_team_enter_vehicle(v, team)
                        && within_repair
                    {
                        hint = HINT_BUILD;
                        hint_val = ((v.health as f32 / v.spec.max_health.max(1) as f32) * 255.0)
                            .round()
                            .clamp(1.0, 255.0) as i32;
                    }
                }
            }
            if hint == HINT_NONE
                && (self.world_ents.scenario_can_use(client_num)
                    || self.can_activate_drop(client_num, self.last_frame_time, world)
                    || self.nearest_available_seat(client_num, world).is_some())
            {
                hint = HINT_ACTIVATE;
            }
        }

        if let Some(player) = self.players.get_mut(&client_num) {
            player.wire_ps.server_cursor_hint = hint;
            player.wire_ps.server_cursor_hint_val = hint_val;
        }
    }
}
