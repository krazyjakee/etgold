//! Vehicle horn, tank main cannon, top MG, passenger personal weapons, and vehicle antilag
//! rewind helpers.

use std::sync::Arc;

use etgold_physics::bg_classes::WP_PANZERFAUST;
use etgold_physics::{
    CollisionWorld, EV_FIRE_WEAPON, VehicleType, snap_vector, vehicle_cannon_muzzle_with_spec,
    vehicle_top_mg_muzzle_with_spec, weapon_entry,
};
use glam::Vec3;

use crate::interest::EntityTeam;
use crate::vehicles::NativeVehicleGameHost;
use crate::vehicles::ordnance::{
    self, Launch, LiveOrdnance, OrdnanceKind, OrdnanceSpec, Path, TANK_SHELL_SPEED,
    means_of_death as mods,
};
use crate::vehicles::player::{
    HitscanShot, PASSENGER_WEAPON_INTERVAL_MS, bullet_weapon_params, clamp_i16, weapon_slot,
};
use crate::vehicles::vehicle_state::{
    ServerVehicle, VehicleAntilagSample, VehicleSoundEvent, VehicleSoundKind,
};

/// Minimum duration (ms) of a single horn tap, so a brief `+attack` press or a single-tick
/// bot passenger call plays a distinct audible honk across several 50 ms snapshots.
pub(in crate::vehicles) const VEHICLE_HORN_TAP_MS: i32 = 450;

/// Extension window (ms) refreshed on every tick while the driver holds `+attack`. Spans
/// several 50 ms snapshots so a dropped snapshot never breaks the looping horn, while releasing
/// `+attack` stops the horn promptly.
pub(in crate::vehicles) const VEHICLE_HORN_HOLD_MS: i32 = 200;

impl NativeVehicleGameHost {
    /// Sound `vehicle_idx`'s horn: `+attack` from a seat with no weapon (the driver seat of an
    /// unarmed vehicle), for humans and bot drivers calling passengers alike. Holding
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

    pub(in crate::vehicles::host) fn fire_tank_top_mg(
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
}

/// Interpolate (or pick the nearest) historical vehicle hull bounds at `target_time_ms`,
/// clamped to `[now_ms - max_rewind_ms, now_ms]`.
pub(super) fn rewound_vehicle_bounds(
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
pub(super) fn rewound_vehicle_occupant_origin(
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
