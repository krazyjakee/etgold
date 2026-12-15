//! Mountable `misc_mg42` emplacements for Native `.egw` maps run by
//! [`NativeVehicleGameHost`]: a port of ET:Legacy `g_misc.c` (`SP_mg42`, `mg42_spawn`,
//! `mg42_think`, `mg42_track`, `mg42_fire`, `mg42_die`, `clamp_playerbehindgun`), the
//! `Cmd_Activate_f` / `Do_Activate_f` mount and dismount, `G_EmplacedGunIsMountable` /
//! `G_EmplacedGunIsRepairable`, the `G_CheckForCursorHints` MG42 hints and
//! `G_RepairEmplacedGun`.
//!
//! The movement side stays in the exact `bg_pmove` port: a gunner carries `EF_MG42_ACTIVE`,
//! `persistant[PERS_HWEAPON_USE]` and the gun's `harc` / `varc` / `centerangles` in `pmext`, so
//! `PM_UpdateViewAngles` clamps the view, `PM_MountedFire` raises `EV_FIRE_WEAPON_MG42` at the
//! `WP_DUMMY_MG42` rate and heats / overheats the gun, and clients predict all of it from the
//! `ET_MG42_BARREL` entity (`origin2 = harc varc`, `angles2 = centre angles`). This module only
//! does what the ET game module does: the entities, mounting, the bullets, damage and repair.
//!
//! Entities: every emplacement owns two slots in `MG42_ENTITY_BASE..MG42_ENTITY_END`: the
//! `ET_MG42_BARREL` gun (`models/multiplayer/mg42/mg42.md3`) and, unless spawnflag 2
//! (`NOTRIPOD`) is set, the solid, damageable `ET_GENERAL` tripod
//! (`models/mapobjects/weapons/mg42b.md3`). Both models are stock pak0 assets registered in
//! `CS_MODELS` like `G_ModelIndex`.
//!
//! This file is compiled as a child module of `vehicles` (`#[path]` in `vehicles.rs`) so it can
//! use the host's private player and hitscan state directly.

#[path = "mg42/state.rs"]
mod state;

use etgold_net::{EntityState, MAX_PS_EVENTS};
use etgold_physics::weapon::{WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET};
use etgold_physics::{
    CollisionWorld, EV_FIRE_WEAPON_MG42, EntityFlags, MASK_PLAYERSOLID, MASK_SOLID,
    PERS_HWEAPON_USE, PmFlags, STAND_MAXS, STAND_MINS, WP_DUMMY_MG42, angle_vectors, snap_vector,
    weapon_entry, weapon_has_type,
};
use glam::Vec3;

pub(super) use state::Mg42State;
use state::{
    BASE_MAXS, BASE_MINS, ET_MG42_BARREL, GUN_MAXS, GUN_MINS, HINT_MG42, Mg42, REST_RETURN_MS,
    evaluate,
};
pub use state::{
    MAX_MG42S, MG42_BASE_MODEL, MG42_DEFAULT_HARC, MG42_DEFAULT_VARC, MG42_ENTITY_BASE,
    MG42_ENTITY_END, MG42_GUN_MODEL, MG42_MULTIPLAYER_HEALTH, Mg42SpawnDef, parse_mg42_spawns,
};

use super::combat::{Blast, DamageCause};
use super::{
    HINT_BUILD, HINT_NONE, HitscanShot, NativeVehicleGameHost, PC_ENGINEER, clamp_i16, mods,
    ray_aabb_distance,
};
use crate::game_abi::GameEngineBridge;
use crate::interest::{EntityTeam, TrackedEntity};

/// `USEDIST`: a gunner further than this from the gun is released (`mg42_think`).
const USEDIST: f32 = 128.0;
/// `CH_ACTIVATE_DIST`: `+activate` / mount hint reach from the eye.
const CH_ACTIVATE_DIST: f32 = 96.0;
/// `CH_BREAKABLE_DIST`: pliers repair reach from the eye.
const CH_BREAKABLE_DIST: f32 = 64.0;
/// `clamp_playerbehindgun`: the gunner stands this far behind the gun.
const GUNNER_BACK_OFFSET: f32 = 36.0;
/// `EMPLACEDGUN_REPAIR_RATE`: repair progress per pliers hit.
const REPAIR_RATE: i32 = 3;
const REPAIR_COMPLETED: i32 = 255;
/// Charge-bar time (ms) one pliers hit on an emplaced gun costs (`G_RepairEmplacedGun`).
const REPAIR_CHARGE_COST_MS: i32 = 150;
/// `infront`: the gun's spawn forward dotted with the direction to the player above this
/// means the player stands in front of the gun and cannot mount it.
const INFRONT_DOT: f32 = 0.3;

/// `MAX_TRACE` (`Fire_Lead_Ext`).
const MG42_RANGE: f32 = 8192.0;

const HINT_FORCENONE: i32 = 1;
const VIEWLOCK_NONE: i32 = 0;
/// `VIEWLOCK_MG42`: lock the client's view onto `viewlocked_entNum`.
const VIEWLOCK_MG42: i32 = 3;
/// `EV_MG42_FIXED` (ET:Legacy `entity_event_t` 35).
const EV_MG42_FIXED: i32 = 35;

/// MG42 target under a player's crosshair.
#[derive(Debug, Clone, Copy)]
struct AimTarget {
    index: usize,
    distance: f32,
}

impl NativeVehicleGameHost {
    /// Spawn every `misc_mg42` of the map (`SP_mg42` / `mg42_spawn`): register the stock models,
    /// link the solid tripods.
    pub(super) fn mg42_init(
        &mut self,
        entity_string: &str,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        self.mg42_shutdown(engine);
        let defs = parse_mg42_spawns(entity_string);
        if defs.is_empty() {
            return;
        }
        if defs.len() > MAX_MG42S {
            tracing::warn!(
                count = defs.len(),
                max = MAX_MG42S,
                "too many misc_mg42 entities; extra emplacements skipped"
            );
        }
        self.mg42.gun_model = Self::register_model_index(engine, MG42_GUN_MODEL);
        self.mg42.base_model = Self::register_model_index(engine, MG42_BASE_MODEL);
        for (idx, def) in defs.iter().take(MAX_MG42S).enumerate() {
            let mut gun = Mg42::from_spawn(idx, def, level_time);
            gun.gate = self.objectives.bsp.visibility.get(&def.targetname).cloned();
            gun.visible = gun.gate.as_ref().is_none_or(|(id, built)| {
                self.objectives
                    .get(id)
                    .is_some_and(|o| o.is_built() == *built)
            });
            if gun.visible
                && let Some(linked) = gun.linked_base()
            {
                engine.link_entity(linked);
            }
            self.mg42.guns.push(gun);
        }
        tracing::info!(
            count = self.mg42.guns.len(),
            "spawned misc_mg42 emplacements"
        );
    }

    /// Keep a coach seat and its dismount anchor in the same moving frame.
    pub(super) fn move_train_seat(
        &mut self,
        index: usize,
        from: Vec3,
        to: Vec3,
        yaw: f32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let Some(seat) = self.mg42.guns.get_mut(index) else {
            return;
        };
        let rotation = glam::Quat::from_rotation_z(yaw.to_radians());
        let transform = |point: Vec3| to + rotation * (point - from);
        seat.origin = transform(seat.origin);
        seat.base_origin = transform(seat.base_origin);
        seat.mount_origin = transform(seat.mount_origin);
        seat.angles.y += yaw;
        seat.apos.tr_base.y += yaw;
        if let Some(linked) = seat.linked_base() {
            engine.link_entity(linked);
        }
    }

    /// Scripted nests exist only while their construction is present.
    pub(super) fn sync_emplacement_visibility(&mut self, engine: &mut dyn GameEngineBridge) {
        for idx in 0..self.mg42.guns.len() {
            let gun = &self.mg42.guns[idx];
            let Some((id, built)) = &gun.gate else {
                continue;
            };
            let visible = self
                .objectives
                .get(id)
                .is_some_and(|o| o.is_built() == *built);
            if visible == gun.visible {
                continue;
            }
            if visible {
                if let Some(linked) = gun.linked_base() {
                    engine.link_entity(linked);
                }
            } else {
                if let Some(base) = gun.base_entity {
                    engine.unlink_entity(base);
                }
                if gun.gunner.is_some() {
                    self.mg42_release(idx, true, engine.collision_world());
                }
            }
            self.mg42.guns[idx].visible = visible;
        }
    }

    /// Unlink and forget every emplacement.
    pub(super) fn mg42_shutdown(&mut self, engine: &mut dyn GameEngineBridge) {
        for g in self.mg42.guns.drain(..) {
            if let Some(base) = g.base_entity {
                engine.unlink_entity(base);
            }
        }
    }

    /// Networked MG42 gun and tripod entities.
    pub(super) fn mg42_entity_states(&self) -> Vec<EntityState> {
        let mut states = self.mg42.entity_states();
        for es in &mut states {
            if let Some(index) = self.mg42.index_of_entity(es.number) {
                self.world_ents.predict_train_seat(index, es);
            }
        }
        states
    }

    /// Append MG42 entities for the interest engine directly into `out` (never LOS-hidden;
    /// distance-culled like props).
    pub(super) fn append_mg42_tracked_entities(&self, out: &mut Vec<TrackedEntity>) {
        if self.mg42.guns.is_empty() {
            return;
        }
        for mut es in self.mg42.entity_states() {
            let index = self.mg42.index_of_entity(es.number);
            if let Some(idx) = index {
                self.world_ents.predict_train_seat(idx, &mut es);
            }
            let (mins, maxs) = if es.e_type == ET_MG42_BARREL {
                (GUN_MINS, GUN_MAXS)
            } else {
                (BASE_MINS, BASE_MAXS)
            };
            let mut tracked = TrackedEntity::new(es, EntityTeam::Neutral, false, mins, maxs);
            tracked.full_rate = index
                .and_then(|idx| self.world_ents.train_seat_ground(idx))
                .is_some();
            out.push(tracked);
        }
    }

    /// MG42 entities for the interest engine (never LOS-hidden; distance-culled like props).
    #[cfg(test)]
    pub(super) fn mg42_tracked_entities(&self) -> Vec<TrackedEntity> {
        let mut out = Vec::new();
        self.append_mg42_tracked_entities(&mut out);
        out
    }

    /// `true` while `client_num` mans an MG42.
    #[must_use]
    pub fn is_mg42_gunner(&self, client_num: i32) -> bool {
        self.mg42.index_of_gunner(client_num).is_some()
    }

    /// Every emplacement as seen by the bot AI: pose, arc, team lock, damage, gunner, and the
    /// spot behind the gun a bot walks to before `+activate` (a little further back than
    /// `clamp_playerbehindgun`, at standing-origin height).
    pub(super) fn mg42_bot_emplacements(&self) -> Vec<crate::bots::mg42::BotMg42Emplacement> {
        self.mg42
            .guns
            .iter()
            .filter(|g| g.visible)
            .map(|g| {
                let center_angles = g.centerangles();
                let yaw = center_angles.y.to_radians();
                let back = Vec3::new(yaw.cos(), yaw.sin(), 0.0) * (GUNNER_BACK_OFFSET + 8.0);
                crate::bots::mg42::BotMg42Emplacement {
                    entity_num: g.gun_entity,
                    origin: g.origin,
                    center_angles,
                    harc: g.harc,
                    varc: g.varc,
                    team: g.team,
                    health: if g.destroyed { 0 } else { g.health.max(0) },
                    max_health: g.max_health,
                    destroyed: g.destroyed,
                    gunner: g.gunner,
                    mount_pos: Vec3::new(
                        g.origin.x - back.x,
                        g.origin.y - back.y,
                        g.origin.z - 24.0,
                    ),
                }
            })
            .collect()
    }

    /// The emplacement whose gun box the player's view ray enters first within `max_dist` of
    /// the eye, unobstructed by world or other solid entities (`Cmd_Activate_f` trace).
    fn mg42_aim_target(
        &self,
        client_num: i32,
        world: &dyn CollisionWorld,
        max_dist: f32,
    ) -> Option<AimTarget> {
        let p = self.players.get(&client_num)?;
        let (forward, right, _) = angle_vectors(p.pm_ps.view_angles);
        let dir = forward.normalize_or_zero();
        let mut eye = p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32);
        if p.pm_ps.leanf != 0.0 {
            eye += right * p.pm_ps.leanf;
        }
        if !eye.is_finite() || dir == Vec3::ZERO {
            return None;
        }
        let mut best: Option<AimTarget> = None;
        for (index, g) in self.mg42.guns.iter().enumerate() {
            if !g.visible {
                continue;
            }
            let (mins, maxs) = g.gun_box();
            let gun_t = ray_aabb_distance(eye, dir, mins, maxs, max_dist);
            let base_t = g
                .base_box()
                .and_then(|(bmins, bmaxs)| ray_aabb_distance(eye, dir, bmins, bmaxs, max_dist));
            let Some(t) = [gun_t, base_t].into_iter().flatten().reduce(f32::min) else {
                continue;
            };
            if best.is_some_and(|b| b.distance <= t) {
                continue;
            }
            let tr = world.trace_world_and_entities(
                eye,
                eye + dir * t,
                Vec3::ZERO,
                Vec3::ZERO,
                g.trace_pass(),
                MASK_SOLID,
                false,
            );
            if tr.start_solid || tr.fraction < 0.999 {
                continue;
            }
            best = Some(AimTarget { index, distance: t });
        }
        best
    }

    /// `G_EmplacedGunIsMountable`.
    fn mg42_is_mountable(&self, index: usize, client_num: i32) -> bool {
        let (Some(g), Some(p)) = (self.mg42.guns.get(index), self.players.get(&client_num)) else {
            return false;
        };
        let ps = &p.pm_ps;
        if g.destroyed
            || g.gunner.is_some()
            || !g.can_team_use(p.team)
            || p.spectator
            || p.health <= 0
            || p.seat.is_some()
            || weapon_has_type(ps.weapon, WEAPON_TYPE_SCOPED | WEAPON_TYPE_SET)
            || ps.pm_flags.contains(PmFlags::DUCKED)
            || ps.eflags.contains(EntityFlags::PRONE)
            || ps.persistant[PERS_HWEAPON_USE] != 0
            || ps.weapon_delay != 0
            || ps.grenade_time_left != 0
        {
            return false;
        }
        let dz = g.origin.z - ps.origin.z;
        if !(0.0..40.0).contains(&dz) {
            return false;
        }
        // `infront(gun, player)`: no mounting from the muzzle side.
        let (gun_forward, _, _) = angle_vectors(g.angles);
        let to_player = (ps.origin - g.origin).normalize_or_zero();
        gun_forward.dot(to_player) <= INFRONT_DOT
    }

    /// `G_EmplacedGunIsRepairable` (for an engineer of an allowed team).
    fn mg42_is_repairable(&self, index: usize, client_num: i32) -> bool {
        let (Some(g), Some(p)) = (self.mg42.guns.get(index), self.players.get(&client_num)) else {
            return false;
        };
        g.destroyed
            && g.can_team_use(p.team)
            && p.player_class == PC_ENGINEER
            && p.health > 0
            && !p.spectator
            && p.seat.is_none()
            && p.pm_ps.persistant[PERS_HWEAPON_USE] == 0
            && !weapon_has_type(p.pm_ps.weapon, WEAPON_TYPE_SCOPED | WEAPON_TYPE_SET)
    }

    /// `+activate` (`Cmd_Activate_f`): a gunner dismounts; otherwise a player looking at a
    /// mountable gun within reach mounts it. Returns `true` when the press was consumed.
    pub(super) fn mg42_activate(&mut self, client_num: i32, world: &dyn CollisionWorld) -> bool {
        if let Some(idx) = self.mg42.index_of_gunner(client_num) {
            self.mg42_release(idx, true, world);
            return true;
        }
        if self.mg42.guns.is_empty()
            || self.players.get(&client_num).is_none_or(|p| {
                p.seat.is_some() || weapon_has_type(p.pm_ps.weapon, WEAPON_TYPE_SET)
            })
        {
            return false;
        }
        let Some(target) = self.mg42_aim_target(client_num, world, CH_ACTIVATE_DIST) else {
            return false;
        };
        if !self.mg42_is_mountable(target.index, client_num) {
            return false;
        }
        self.mg42_mount(target.index, client_num);
        true
    }

    /// `Do_Activate_f` (emplaced gun branch) + the first `mg42_think`.
    fn mg42_mount(&mut self, index: usize, client_num: i32) {
        let now = self.last_frame_time;
        let Some(g) = self.mg42.guns.get_mut(index) else {
            return;
        };
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        let (forward, _, _) = angle_vectors(evaluate(&g.apos, now));
        let mut point = g.origin - forward * GUNNER_BACK_OFFSET;
        point.z = p.pm_ps.origin.z;
        g.mount_origin = if point.is_finite() {
            point
        } else {
            p.pm_ps.origin
        };
        g.gunner = Some(client_num);
        g.gunner_backup_weapon_time = p.pm_ps.weapon_time;
        g.rest_until_ms = now.saturating_add(REST_RETURN_MS);

        let ps = &mut p.pm_ps;
        ps.velocity = Vec3::ZERO;
        ps.ext.harc = g.harc;
        ps.ext.varc = g.varc;
        ps.ext.centerangles = g.centerangles();
        ps.weapon_time = g.backup_weapon_time;
        let dummy = WP_DUMMY_MG42 as usize;
        ps.ext.weap_heat[dummy] = g.heat;
        ps.ammo[dummy] = g.heat as i32;
        ps.eflags.remove(EntityFlags::ZOOMING | EntityFlags::FIRING);
        ps.eflags.insert(EntityFlags::MG42_ACTIVE);
        ps.pm_flags.remove(PmFlags::DUCKED);
        ps.persistant[PERS_HWEAPON_USE] = 1;
        ps.viewlocked = VIEWLOCK_MG42;

        let wire = &mut p.wire_ps;
        wire.velocity = Vec3::ZERO;
        wire.weapon_time = ps.weapon_time;
        wire.ammo[dummy] = clamp_i16(ps.ammo[dummy]);
        wire.e_flags = (wire.e_flags
            & !((EntityFlags::ZOOMING | EntityFlags::FIRING).bits() as i32))
            | EntityFlags::MG42_ACTIVE.bits() as i32;
        wire.pm_flags &= !(PmFlags::DUCKED.bits() as i32);
        wire.persistant[PERS_HWEAPON_USE] = 1;
        wire.viewlocked = VIEWLOCK_MG42;
        wire.viewlocked_ent_num = g.gun_entity;
        wire.server_cursor_hint = HINT_NONE;
        wire.server_cursor_hint_val = 0;
        tracing::debug!(client_num, gun = g.gun_entity, "mounted MG42");
    }

    /// Release the gunner of `index` (`mg42_stopusing` / the dismount half of
    /// `Cmd_Activate_f`). `restore_position` moves a gunner left inside something solid back
    /// to where they mounted.
    fn mg42_release(&mut self, index: usize, restore_position: bool, world: &dyn CollisionWorld) {
        let Some(g) = self.mg42.guns.get_mut(index) else {
            return;
        };
        let Some(client_num) = g.gunner.take() else {
            return;
        };
        g.rest_until_ms = self.last_frame_time.saturating_add(REST_RETURN_MS);
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        let dummy = WP_DUMMY_MG42 as usize;
        let ps = &mut p.pm_ps;
        if !p.spectator && p.health > 0 {
            g.heat = ps.ext.weap_heat[dummy].max(0.0);
            g.backup_weapon_time = ps.weapon_time.max(0);
        }
        ps.weapon_time = g.gunner_backup_weapon_time.max(0);
        ps.eflags
            .remove(EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE);
        ps.persistant[PERS_HWEAPON_USE] = 0;
        ps.viewlocked = VIEWLOCK_NONE;
        if restore_position && p.health > 0 && !p.spectator {
            let tr = world.trace_world_and_entities(
                ps.origin,
                ps.origin,
                STAND_MINS,
                STAND_MAXS,
                client_num,
                MASK_PLAYERSOLID,
                true,
            );
            if (tr.start_solid || tr.all_solid) && g.mount_origin.is_finite() {
                ps.origin = g.mount_origin;
                p.wire_ps.origin = g.mount_origin;
            }
        }
        let wire = &mut p.wire_ps;
        wire.weapon_time = ps.weapon_time;
        wire.e_flags &= !((EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE).bits() as i32);
        wire.persistant[PERS_HWEAPON_USE] = 0;
        wire.viewlocked = VIEWLOCK_NONE;
        wire.viewlocked_ent_num = 0;
        tracing::debug!(client_num, gun = g.gun_entity, "released MG42");
    }

    /// `true` when the gunner of `index` may keep manning it (`mg42_think`'s checks).
    fn mg42_gunner_valid(&self, index: usize) -> bool {
        let Some(g) = self.mg42.guns.get(index) else {
            return false;
        };
        let Some(cid) = g.gunner else {
            return false;
        };
        self.players.get(&cid).is_some_and(|p| {
            !p.spectator
                && p.health > 0
                && p.seat.is_none()
                && !g.destroyed
                && g.can_team_use(p.team)
                && p.pm_ps.eflags.contains(EntityFlags::MG42_ACTIVE)
                && p.pm_ps.origin.distance(g.origin) < USEDIST
        })
    }

    /// Before a gunner's `pmove`: re-seed the gun's arcs into `pmext` (as `ClientThink_real`
    /// keeps them) and remember the event sequence to pick up `EV_FIRE_WEAPON_MG42`.
    pub(super) fn mg42_prepare_pmove(&mut self, client_num: i32, world: &dyn CollisionWorld) {
        let Some(idx) = self.mg42.index_of_gunner(client_num) else {
            return;
        };
        if !self.mg42_gunner_valid(idx) {
            self.mg42_release(idx, false, world);
            return;
        }
        let g = &mut self.mg42.guns[idx];
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        let ps = &mut p.pm_ps;
        ps.ext.harc = g.harc;
        ps.ext.varc = g.varc;
        ps.ext.centerangles = g.centerangles();
        ps.persistant[PERS_HWEAPON_USE] = 1;
        // ATVI Wolfenstein Misc #433: no crouching behind the gun.
        ps.pm_flags.remove(PmFlags::DUCKED);
        g.pre_pmove_event_sequence = ps.event_sequence;
    }

    /// After a gunner's `pmove`: keep them behind the gun (`clamp_playerbehindgun`), restore
    /// the MG42 view lock (`mg42_touch`) and fire every `EV_FIRE_WEAPON_MG42` pmove raised
    /// (`mg42_fire`).
    pub(super) fn mg42_after_pmove(
        &mut self,
        client_num: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(idx) = self.mg42.index_of_gunner(client_num) else {
            return;
        };
        let coach = self.world_ents.train_seat_ground(idx);
        let (gun_angles, gun_origin, gun_entity, pre_seq) = {
            let g = &self.mg42.guns[idx];
            // Keep the passenger's collision box fixed in the coach aisle as
            // the view turns. Swinging it into the fittings blocks the mover.
            let angles = if coach.is_some() {
                g.angles
            } else {
                evaluate(&g.apos, level_time)
            };
            (angles, g.origin, g.gun_entity, g.pre_pmove_event_sequence)
        };
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        let (forward, _, _) = angle_vectors(gun_angles);
        let mut point = gun_origin - forward * GUNNER_BACK_OFFSET;
        point.z = p.pm_ps.origin.z;
        if let Some((ground, floor)) = coach {
            // Rounding removes pmove's fractional floor clearance and can
            // make the next coupled push roll back all four cars.
            point.z = floor - STAND_MINS.z + etgold_physics::SURFACE_CLIP_EPSILON;
            p.pm_ps.ground_entity_num = ground;
            p.wire_ps.ground_entity_num = ground;
        } else {
            snap_vector(&mut point);
        }
        if point.is_finite() {
            p.pm_ps.origin = point;
            p.wire_ps.origin = point;
        }
        p.pm_ps.velocity.x = 0.0;
        p.pm_ps.velocity.y = 0.0;
        p.wire_ps.velocity = p.pm_ps.velocity;
        p.pm_ps.viewlocked = VIEWLOCK_MG42;
        p.wire_ps.viewlocked = VIEWLOCK_MG42;
        p.wire_ps.viewlocked_ent_num = gun_entity;
        p.wire_ps.persistant[PERS_HWEAPON_USE] = 1;
        p.wire_ps.server_cursor_hint = HINT_NONE;
        p.wire_ps.server_cursor_hint_val = 0;

        let new_events = p
            .pm_ps
            .event_sequence
            .wrapping_sub(pre_seq)
            .clamp(0, MAX_PS_EVENTS as i32);
        let mut shots = 0;
        for back in (1..=new_events).rev() {
            let seq = p.pm_ps.event_sequence.wrapping_sub(back);
            let slot = (seq as u32 as usize) & (MAX_PS_EVENTS - 1);
            if p.pm_ps.events[slot] == EV_FIRE_WEAPON_MG42 {
                shots += 1;
            }
        }
        self.mg42.guns[idx].pre_pmove_event_sequence = p.pm_ps.event_sequence;
        // Firing never ends spawn / revive protection (ET lets `PW_INVULNERABLE` expire).
        if shots > 0 {
            p.fired_since_spawn = true;
        }
        for _ in 0..shots {
            self.mg42_fire(idx, client_num, level_time, world);
        }
    }

    /// `mg42_fire` / `Fire_Lead_Ext`: one `WP_DUMMY_MG42` bullet from the gun along the
    /// gunner's view, with the table damage and spread scaled by the gunner's aim spread.
    fn mg42_fire(
        &mut self,
        index: usize,
        client_num: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((angles, aim_spread)) = self
            .players
            .get(&client_num)
            .map(|p| (p.pm_ps.view_angles, p.pm_ps.aim_spread_scale))
        else {
            return;
        };
        let Some(g) = self.mg42.guns.get(index) else {
            return;
        };
        let (forward, right, up) = angle_vectors(angles);
        let forward = forward.normalize_or_zero();
        if forward == Vec3::ZERO {
            return;
        }
        let mut muzzle = g.origin;
        if g.high {
            muzzle += up * 16.0;
        }
        snap_vector(&mut muzzle);
        let pass = g.trace_pass();
        // ET:Legacy weapon table: `WP_DUMMY_MG42` damage 20, spread 100 (not in the pmove
        // table, which only carries the movement-side columns).
        let damage = 20;
        let base_spread = 100.0_f32;
        let aim_scale = (aim_spread as f32 / 255.0 + 0.15).min(1.0);
        let spread = base_spread * aim_scale;
        let dir = if self.bullet_spread && spread > 0.0 {
            let r = self.crandom() * spread;
            let u = self.crandom() * spread;
            (forward * MG42_RANGE + right * r + up * u).normalize_or_zero()
        } else {
            forward
        };
        if dir == Vec3::ZERO || !muzzle.is_finite() {
            return;
        }
        let shot = HitscanShot {
            damage,
            range: MG42_RANGE,
            falloff: false,
            // `modTable[MOD_MACHINEGUN].isHeadshot` is false, and `Fire_Lead_Ext` skips
            // `G_HistoricalTrace`.
            headshot_bonus: false,
            antilag: false,
            cause: DamageCause::new(mods::MOD_MACHINEGUN, WP_DUMMY_MG42),
        };
        self.apply_hitscan_shot(client_num, pass, muzzle, dir, shot, level_time, world);
    }

    /// Per-frame emplacement upkeep (`mg42_think`): release gunners who died, left or walked
    /// off, slew manned guns to their gunner's view, cool idle guns and swing them back to rest.
    pub(super) fn mg42_run_frame(
        &mut self,
        level_time: i32,
        dt_ms: i32,
        world: &dyn CollisionWorld,
    ) {
        let mg = weapon_entry(WP_DUMMY_MG42);
        for idx in 0..self.mg42.guns.len() {
            if self.mg42.guns[idx].gunner.is_some() && !self.mg42_gunner_valid(idx) {
                self.mg42_release(idx, false, world);
            }
            let gunner_view = self.mg42.guns[idx]
                .gunner
                .and_then(|cid| self.players.get(&cid))
                .map(|p| {
                    (
                        p.pm_ps.view_angles,
                        p.pm_ps.ext.weap_heat[WP_DUMMY_MG42 as usize],
                    )
                });
            let g = &mut self.mg42.guns[idx];
            if let Some((view, heat)) = gunner_view {
                g.heat = heat.max(0.0);
                g.rest_until_ms = level_time.saturating_add(REST_RETURN_MS);
                if view.is_finite() {
                    g.slew_to(view, level_time);
                }
                continue;
            }
            if g.heat > 0.0 {
                g.heat = (g.heat - mg.cool_rate as f32 * dt_ms as f32 * 0.001).max(0.0);
            }
            if g.backup_weapon_time > 0 {
                g.backup_weapon_time = (g.backup_weapon_time - dt_ms).max(0);
            }
            if g.rest_until_ms > level_time {
                let rest = g.rest_angles();
                g.slew_to(rest, level_time);
            }
        }
    }

    /// Cursor hints for emplaced guns (`G_CheckForCursorHints`): `HINT_MG42` over a mountable
    /// gun, `HINT_BUILD` with the repair progress for an engineer at a destroyed one, and
    /// `HINT_FORCENONE` otherwise. Runs after the vehicle hints and only overrides them when an
    /// MG42 is the closest thing under the crosshair.
    pub(super) fn mg42_cursor_hint(&mut self, client_num: i32, world: &dyn CollisionWorld) {
        if self.mg42.guns.is_empty() {
            return;
        }
        if self.mg42.index_of_gunner(client_num).is_some() {
            if let Some(p) = self.players.get_mut(&client_num) {
                p.wire_ps.server_cursor_hint = HINT_NONE;
                p.wire_ps.server_cursor_hint_val = 0;
            }
            return;
        }
        let eligible = self
            .players
            .get(&client_num)
            .is_some_and(|p| !p.spectator && p.health > 0 && p.seat.is_none());
        if !eligible {
            return;
        }
        let Some(target) = self.mg42_aim_target(client_num, world, CH_ACTIVATE_DIST) else {
            return;
        };
        let (hint, val) = if self.mg42_is_mountable(target.index, client_num) {
            (HINT_MG42, 0)
        } else if target.distance <= CH_BREAKABLE_DIST
            && self.mg42_is_repairable(target.index, client_num)
        {
            (
                HINT_BUILD,
                self.mg42.guns[target.index].repair.clamp(0, 255),
            )
        } else {
            (HINT_FORCENONE, 0)
        };
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.server_cursor_hint = hint;
            p.wire_ps.server_cursor_hint_val = val;
        }
    }

    /// `Weapon_Engineer` → `G_RepairEmplacedGun` for one pliers hit. Returns `true` when the
    /// pliers were aimed at a repairable MG42 (the hit is used up even without charge).
    pub(super) fn mg42_try_repair(
        &mut self,
        client_num: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        if self.mg42.guns.is_empty() {
            return false;
        }
        let Some(target) = self.mg42_aim_target(client_num, world, CH_BREAKABLE_DIST) else {
            return false;
        };
        if !self.mg42_is_repairable(target.index, client_num) {
            return false;
        }
        let team = self
            .players
            .get(&client_num)
            .map_or(EntityTeam::Neutral, |p| p.team);
        let charge = self.team_charge_times(team).engineer;
        let Some(p) = self.players.get_mut(&client_num) else {
            return false;
        };
        // "Ammo" for the repair is the class charge bar.
        let mut weapon_time = p.pm_ps.class_weapon_time;
        if weapon_time.saturating_add(charge) < level_time {
            weapon_time = level_time.saturating_sub(charge);
        }
        weapon_time = weapon_time.saturating_add(REPAIR_CHARGE_COST_MS);
        if weapon_time > level_time {
            return true;
        }
        p.pm_ps.class_weapon_time = weapon_time;
        p.wire_ps.class_weapon_time = weapon_time;
        let g = &mut self.mg42.guns[target.index];
        g.repair = (g.repair + REPAIR_RATE).min(REPAIR_COMPLETED);
        if g.repair < REPAIR_COMPLETED {
            return true;
        }
        g.destroyed = false;
        g.repair = 0;
        g.health = g.max_health;
        g.heat = 0.0;
        g.backup_weapon_time = 0;
        let gun_entity = g.gun_entity;
        p.push_entity_event(EV_MG42_FIXED, 0);
        self.ordnance.server_commands.push((
            client_num,
            "cp \"You have repaired the MG 42\" 1".to_owned(),
        ));
        tracing::debug!(client_num, gun = gun_entity, "repaired MG42");
        true
    }

    /// Bullet damage to an emplacement whose tripod `hit_entity` stopped the shot.
    pub(super) fn mg42_bullet_hit(
        &mut self,
        hit_entity: i32,
        attacker: i32,
        damage: i32,
        world: &dyn CollisionWorld,
    ) {
        if let Some(idx) = self.mg42.index_of_entity(hit_entity) {
            self.mg42_damage(idx, attacker, damage, world);
        }
    }

    /// `G_RadiusDamage` against emplacements: linear falloff to the closest point of the gun /
    /// tripod boxes, blocked by solid world between them.
    pub(super) fn mg42_radius_damage(&mut self, blast: &Blast, world: &dyn CollisionWorld) {
        if self.mg42.guns.is_empty()
            || !blast.origin.is_finite()
            || blast.damage.is_nan()
            || blast.damage <= 0.0
        {
            return;
        }
        let radius = if blast.radius.is_finite() {
            blast.radius.max(1.0)
        } else {
            1.0
        };
        let mut hits = Vec::new();
        for (idx, g) in self.mg42.guns.iter().enumerate() {
            if !g.visible || g.destroyed {
                continue;
            }
            let (mut mins, mut maxs) = g.gun_box();
            if let Some((bmins, bmaxs)) = g.base_box() {
                mins = mins.min(bmins);
                maxs = maxs.max(bmaxs);
            }
            let closest = blast.origin.clamp(mins, maxs);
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
                    g.trace_pass(),
                    MASK_SOLID,
                    false,
                );
                if tr.start_solid || tr.fraction < 1.0 {
                    continue;
                }
            }
            let dmg = (blast.damage * (1.0 - dist / radius)) as i32;
            if dmg > 0 {
                hits.push((idx, dmg));
            }
        }
        for (idx, dmg) in hits {
            self.mg42_damage(idx, blast.attacker, dmg, world);
        }
    }

    /// `G_Damage` on an emplacement, and `mg42_die` when it runs out of health. A gun locked
    /// to a team ignores that team's fire; neutral guns take damage from everyone, as in ET.
    fn mg42_damage(
        &mut self,
        index: usize,
        attacker: i32,
        damage: i32,
        world: &dyn CollisionWorld,
    ) {
        if damage <= 0 {
            return;
        }
        let attacker_team = self
            .players
            .get(&attacker)
            .map_or(EntityTeam::Neutral, |p| p.team);
        let Some(g) = self.mg42.guns.get_mut(index) else {
            return;
        };
        if g.destroyed || (g.team != EntityTeam::Neutral && g.team == attacker_team) {
            return;
        }
        g.health = g.health.saturating_sub(damage);
        if g.health > 0 {
            return;
        }
        // `mg42_die`: smoking wreck (frame 2) until an engineer repairs it.
        g.health = 0;
        g.destroyed = true;
        g.repair = 0;
        let gun_entity = g.gun_entity;
        self.mg42_release(index, true, world);
        let g = &mut self.mg42.guns[index];
        g.heat = 0.0;
        g.backup_weapon_time = 0;
        tracing::debug!(gun = gun_entity, attacker, "MG42 destroyed");
    }
}
