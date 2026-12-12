//! Data-driven custom vehicle weapon firing, burst stepping, heat cooling, and projectile gravity.

use std::sync::Arc;

use etgold_physics::bg_classes::{WP_MORTAR_SET, WP_PANZERFAUST};
use etgold_physics::vehicle::definition::{
    DynamicVehicleWeaponSpec, VehicleWeaponFireMode, vehicle_seat_weapon_muzzle_with_spec,
};
use etgold_physics::{CollisionWorld, MASK_SHOT, snap_vector};
use glam::Vec3;

use super::Blast;
use crate::interest::EntityTeam;
use crate::vehicles::NativeVehicleGameHost;
use crate::vehicles::combat::DamageCause;
use crate::vehicles::ordnance::{
    self, Launch, LiveOrdnance, OrdnanceKind, OrdnanceSpec, Path, means_of_death as mod_,
};
use crate::vehicles::vehicle_state::{
    VEHICLE_WEAPON_MAX_RANGE, VehicleSoundEvent, VehicleSoundKind, VehicleWeaponSlotState,
};

/// Standard id Tech 3 `DEFAULT_GRAVITY` (units/s²) scaled by custom weapon `gravity_scale`.
pub(super) const CUSTOM_PROJECTILE_GRAVITY: f32 = 800.0;

impl NativeVehicleGameHost {
    pub(super) fn custom_projectile_gravity_for(&self, ordnance_ent: i32) -> Option<f32> {
        self.vehicles.iter().find_map(|v| {
            v.custom_projectile_gravity
                .iter()
                .find(|&&(e, _)| e == ordnance_ent)
                .map(|&(_, g)| g)
        })
    }

    pub(super) fn remove_custom_projectile_gravity(&mut self, ordnance_ent: i32) {
        for v in &mut self.vehicles {
            v.custom_projectile_gravity
                .retain(|&(e, _)| e != ordnance_ent);
        }
    }

    /// Fire a custom or extended data-driven vehicle weapon bound to `seat_index`.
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

    /// Advance pending multi-round bursts and cool heat for custom vehicle weapons.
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

                self.launch_vehicle_projectile(
                    vehicle_idx,
                    vehicle_ent,
                    shooter_client,
                    shooter_team,
                    muzzle,
                    dir,
                    weapon.projectile_speed.max(100.0),
                    weapon.gravity_scale,
                    shell_spec,
                    &weapon.slot,
                    level_time,
                    world,
                )
            }
        }
    }

    /// Launch a vehicle cannon or custom projectile from `muzzle` along `dir`, handling immediate
    /// 16-unit muzzle clearance detonation, ordnance slot allocation, velocity snapping, gravity
    /// mode selection, and `LiveOrdnance` registration.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::vehicles) fn launch_vehicle_projectile(
        &mut self,
        vehicle_idx: usize,
        vehicle_ent: i32,
        shooter_client: i32,
        shooter_team: EntityTeam,
        muzzle: Vec3,
        dir: Vec3,
        speed: f32,
        gravity_scale: f32,
        shell_spec: OrdnanceSpec,
        weapon_label: &str,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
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
            return true;
        }

        let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
            tracing::warn!(
                shooter_client,
                vehicle_ent,
                slot = weapon_label,
                "ordnance entity pool exhausted; vehicle projectile discarded"
            );
            return false;
        };
        let mut delta = dir * speed;
        snap_vector(&mut delta);
        let g_scale = gravity_scale.clamp(0.0, 4.0);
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
