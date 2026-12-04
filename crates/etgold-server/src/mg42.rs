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

use std::collections::HashMap;

use etgold_net::{EntityState, MAX_PS_EVENTS, Trajectory, TrajectoryType};
use etgold_physics::weapon::{WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET};
use etgold_physics::{
    CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, EV_FIRE_WEAPON_MG42, EntityFlags, LinkedEntity,
    MASK_PLAYERSOLID, MASK_SOLID, PERS_HWEAPON_USE, PmFlags, STAND_MAXS, STAND_MINS, WP_DUMMY_MG42,
    angle_vectors, snap_vector, weapon_entry, weapon_has_type,
};
use glam::Vec3;

use super::combat::{Blast, DamageCause};
use super::{
    HINT_BUILD, HINT_NONE, HitscanShot, NativeVehicleGameHost, PC_ENGINEER, VEHICLE_ENTITY_BASE,
    clamp_i16, encode_box_solid, mods, parse_entity_blocks, parse_team, parse_vec3,
    ray_aabb_distance,
};
use crate::game_abi::GameEngineBridge;
use crate::interest::{EntityTeam, TrackedEntity};

/// First entity slot used by MG42 emplacements (clients use `0..128`, vehicles start at
/// [`VEHICLE_ENTITY_BASE`]). Each emplacement takes two slots: gun, then tripod.
pub const MG42_ENTITY_BASE: i32 = 416;
/// One past the last MG42 entity slot.
pub const MG42_ENTITY_END: i32 = VEHICLE_ENTITY_BASE;
/// Most emplacements one map can spawn (two entity slots each).
pub const MAX_MG42S: usize = ((MG42_ENTITY_END - MG42_ENTITY_BASE) / 2) as usize;

/// `MG42_MULTIPLAYER_HEALTH`: default and repaired emplacement health.
pub const MG42_MULTIPLAYER_HEALTH: i32 = 350;
/// `SP_mg42` default half horizontal arc (degrees, left and right of the spawn yaw).
pub const MG42_DEFAULT_HARC: f32 = 57.5;
/// `SP_mg42` minimum explicit `harc`.
const MG42_MIN_HARC: f32 = 45.0;
/// `SP_mg42` default vertical arc (degrees up; half of it down).
pub const MG42_DEFAULT_VARC: f32 = 45.0;
/// Upper bound on map-supplied health (untrusted data).
const MG42_MAX_HEALTH: i32 = 100_000;

/// `USEDIST`: a gunner further than this from the gun is released (`mg42_think`).
const USEDIST: f32 = 128.0;
/// `CH_ACTIVATE_DIST`: `+activate` / mount hint reach from the eye.
const CH_ACTIVATE_DIST: f32 = 96.0;
/// `CH_BREAKABLE_DIST`: pliers repair reach from the eye.
const CH_BREAKABLE_DIST: f32 = 64.0;
/// `clamp_playerbehindgun`: the gunner stands this far behind the gun.
const GUNNER_BACK_OFFSET: f32 = 36.0;
/// `mg42_track` / `mg42_think` slew window (ms).
const TRACK_MS: i32 = 50;
/// The unmanned gun swings back to rest for this long after release (`timestamp`).
const REST_RETURN_MS: i32 = 1_000;
/// `EMPLACEDGUN_REPAIR_RATE`: repair progress per pliers hit.
const REPAIR_RATE: i32 = 3;
/// `EMPLACEDGUN_TASK_COMPLETED`.
const REPAIR_COMPLETED: i32 = 255;
/// Charge-bar time (ms) one pliers hit on an emplaced gun costs (`G_RepairEmplacedGun`).
const REPAIR_CHARGE_COST_MS: i32 = 150;
/// `infront`: the gun's spawn forward dotted with the direction to the player above this
/// means the player stands in front of the gun and cannot mount it.
const INFRONT_DOT: f32 = 0.3;

/// `MAX_TRACE` (`Fire_Lead_Ext`).
const MG42_RANGE: f32 = 8192.0;

/// `ET_GENERAL`.
const ET_GENERAL: i32 = 0;
/// `ET_MG42_BARREL` (ET:Legacy / ETGold Native numbering).
const ET_MG42_BARREL: i32 = 44;
/// `EF_SMOKING`: destroyed guns smoke.
const EF_SMOKING: i32 = 0x0000_2000;
/// `HINT_FORCENONE`.
const HINT_FORCENONE: i32 = 1;
/// `HINT_MG42`.
const HINT_MG42: i32 = 8;
/// `VIEWLOCK_NONE`.
const VIEWLOCK_NONE: i32 = 0;
/// `VIEWLOCK_MG42`: lock the client's view onto `viewlocked_entNum`.
const VIEWLOCK_MG42: i32 = 3;
/// `EV_MG42_FIXED` (ET:Legacy `entity_event_t` 35).
const EV_MG42_FIXED: i32 = 35;

/// `CS_MODELS`.
const CS_MODELS: u16 = 64;
/// `MAX_MODELS`.
const MAX_MODELS: u16 = 256;

/// Stock pak0 gun model (`mg42_spawn`).
pub const MG42_GUN_MODEL: &str = "models/multiplayer/mg42/mg42.md3";
/// Stock pak0 tripod model (`mg42_spawn`; pak0 ships it as `.mdc`, loaded by fallback).
pub const MG42_BASE_MODEL: &str = "models/mapobjects/weapons/mg42b.md3";

/// Gun trigger box (`mg42_spawn`).
const GUN_MINS: Vec3 = Vec3::new(-24.0, -24.0, -8.0);
const GUN_MAXS: Vec3 = Vec3::new(24.0, 24.0, 48.0);
/// Tripod solid box (`mg42_spawn`).
const BASE_MINS: Vec3 = Vec3::new(-8.0, -8.0, -8.0);
const BASE_MAXS: Vec3 = Vec3::new(8.0, 8.0, 48.0);

/// One `misc_mg42` parsed from the entity lump.
#[derive(Debug, Clone, PartialEq)]
pub struct Mg42SpawnDef {
    /// Map `origin` (the gun sits 24 units above it, the tripod 24 below).
    pub origin: Vec3,
    /// Spawn angles (`angles`, or yaw from `angle`).
    pub angles: Vec3,
    /// Half horizontal fire arc in degrees.
    pub harc: f32,
    /// Vertical fire arc in degrees (up; half of it down).
    pub varc: f32,
    /// Full health.
    pub health: i32,
    /// Team allowed to mount it (`Neutral` = anyone).
    pub team: EntityTeam,
    /// Spawnflag 1 (`HIGH`): the muzzle is 16 units higher.
    pub high: bool,
    /// Spawnflag 2 (`NOTRIPOD`): no solid tripod; only explosions can damage the gun.
    pub no_tripod: bool,
}

fn angle_normalize_180(a: f32) -> f32 {
    let a = a.rem_euclid(360.0);
    if a > 180.0 { a - 360.0 } else { a }
}

fn parse_f32(props: &HashMap<String, String>, key: &str) -> Option<f32> {
    props
        .get(key)
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
}

/// Parse every `misc_mg42` (`SP_mg42` defaults: `harc` 57.5 with an explicit minimum of 45,
/// `varc` 45, health [`MG42_MULTIPLAYER_HEALTH`]). Bad values fall back to the defaults with a
/// warning; entities without a usable `origin` are skipped.
#[must_use]
pub fn parse_mg42_spawns(entity_string: &str) -> Vec<Mg42SpawnDef> {
    let mut out = Vec::new();
    for props in parse_entity_blocks(entity_string) {
        if !props
            .get("classname")
            .is_some_and(|c| c.eq_ignore_ascii_case("misc_mg42"))
        {
            continue;
        }
        let Some(origin) = props.get("origin").and_then(|s| parse_vec3(s)) else {
            tracing::warn!("misc_mg42 without a valid origin; skipped");
            continue;
        };
        let angles = props
            .get("angles")
            .and_then(|s| parse_vec3(s))
            .or_else(|| parse_f32(&props, "angle").map(|yaw| Vec3::new(0.0, yaw, 0.0)))
            .unwrap_or(Vec3::ZERO);
        let harc = match parse_f32(&props, "harc") {
            None | Some(0.0) => MG42_DEFAULT_HARC,
            Some(v) if v > 0.0 => v.clamp(MG42_MIN_HARC, 180.0),
            Some(v) => {
                tracing::warn!(harc = v, ?origin, "misc_mg42 negative harc; using default");
                MG42_DEFAULT_HARC
            }
        };
        let varc = match parse_f32(&props, "varc") {
            None | Some(0.0) => MG42_DEFAULT_VARC,
            Some(v) if v > 0.0 => v.min(180.0),
            Some(v) => {
                tracing::warn!(varc = v, ?origin, "misc_mg42 negative varc; using default");
                MG42_DEFAULT_VARC
            }
        };
        let health = match props.get("health").map(|s| s.trim().parse::<i32>()) {
            None => MG42_MULTIPLAYER_HEALTH,
            Some(Ok(0)) => MG42_MULTIPLAYER_HEALTH,
            Some(Ok(v)) if v > 0 => v.min(MG42_MAX_HEALTH),
            Some(_) => {
                tracing::warn!(?origin, "misc_mg42 invalid health; using default");
                MG42_MULTIPLAYER_HEALTH
            }
        };
        let team = props.get("team").map_or(EntityTeam::Neutral, |t| {
            let parsed = parse_team(t);
            let t = t.trim();
            if parsed == EntityTeam::Neutral
                && !t.is_empty()
                && !t.eq_ignore_ascii_case("any")
                && !t.eq_ignore_ascii_case("none")
                && t != "0"
            {
                tracing::warn!(
                    team = t,
                    ?origin,
                    "misc_mg42 unknown team; usable by anyone"
                );
            }
            parsed
        });
        let spawnflags = props
            .get("spawnflags")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        out.push(Mg42SpawnDef {
            origin,
            angles,
            harc,
            varc,
            health,
            team,
            high: spawnflags & 1 != 0,
            no_tripod: spawnflags & 2 != 0,
        });
    }
    out
}

/// `G_ModelIndex`: the `CS_MODELS` slot holding `path`, registering it in the first free slot.
fn model_index(engine: &mut dyn GameEngineBridge, path: &str) -> i32 {
    for i in 1..MAX_MODELS {
        let cs = engine.get_configstring(CS_MODELS + i);
        let cs = cs.trim();
        if cs.is_empty() {
            engine.set_configstring(CS_MODELS + i, path);
            return i32::from(i);
        }
        if cs.eq_ignore_ascii_case(path) {
            return i32::from(i);
        }
    }
    tracing::warn!(path, "CS_MODELS full; MG42 model not registered");
    0
}

/// `BG_EvaluateTrajectory` for the stationary / `TR_LINEAR_STOP` angle trajectories used here.
fn evaluate(tr: &Trajectory, at: i32) -> Vec3 {
    match tr.tr_type {
        TrajectoryType::LinearStop => {
            let mut at = at;
            if tr.tr_duration > 0 && at > tr.tr_time.saturating_add(tr.tr_duration) {
                at = tr.tr_time.saturating_add(tr.tr_duration);
            }
            let dt = at.saturating_sub(tr.tr_time).max(0) as f32 * 0.001;
            tr.tr_base + tr.tr_delta * dt
        }
        _ => tr.tr_base,
    }
}

fn stationary(base: Vec3) -> Trajectory {
    Trajectory {
        tr_type: TrajectoryType::Stationary,
        tr_type_raw: TrajectoryType::Stationary as i32,
        tr_base: base,
        ..Default::default()
    }
}

/// Server state of one emplacement (`misc_mg42` gun + `misc_mg42base` tripod).
#[derive(Debug, Clone)]
pub(super) struct Mg42 {
    gun_entity: i32,
    base_entity: Option<i32>,
    /// Gun origin (`s.pos.trBase`, map origin + 24).
    origin: Vec3,
    /// Tripod origin (map origin - 24).
    base_origin: Vec3,
    /// Spawn angles (`s.angles`): the arc centre.
    angles: Vec3,
    harc: f32,
    varc: f32,
    high: bool,
    team: EntityTeam,
    max_health: i32,
    /// Damage pool (the tripod's `health`).
    health: i32,
    /// Repair progress of a destroyed gun (the gun's `health`, `0..=255`).
    repair: i32,
    /// `s.frame == 2`: destroyed, waiting for an engineer.
    destroyed: bool,
    /// `r.ownerNum` while manned.
    gunner: Option<i32>,
    /// Where the gunner mounted (`TargetAngles`), restored when dismounting into solid.
    mount_origin: Vec3,
    /// `mg42weapHeat`.
    heat: f32,
    /// Gun's `backupWeaponTime` (overheat lockout survives dismounting).
    backup_weapon_time: i32,
    /// Gunner's own `backupWeaponTime`, restored on dismount.
    gunner_backup_weapon_time: i32,
    /// Gunner `event_sequence` before the current command's pmove.
    pre_pmove_event_sequence: i32,
    /// `s.apos`.
    apos: Trajectory,
    /// `timestamp`: swing back to rest until then.
    rest_until_ms: i32,
}

impl Mg42 {
    fn from_spawn(index: usize, def: &Mg42SpawnDef, level_time: i32) -> Self {
        let gun_entity = MG42_ENTITY_BASE + 2 * index as i32;
        let mut apos = stationary(def.angles);
        apos.tr_type = TrajectoryType::LinearStop;
        apos.tr_type_raw = TrajectoryType::LinearStop as i32;
        Self {
            gun_entity,
            base_entity: (!def.no_tripod).then_some(gun_entity + 1),
            origin: def.origin + Vec3::new(0.0, 0.0, 24.0),
            base_origin: def.origin - Vec3::new(0.0, 0.0, 24.0),
            angles: def.angles,
            harc: def.harc,
            varc: def.varc,
            high: def.high,
            team: def.team,
            max_health: def.health,
            health: def.health,
            repair: 0,
            destroyed: false,
            gunner: None,
            mount_origin: def.origin,
            heat: 0.0,
            backup_weapon_time: 0,
            gunner_backup_weapon_time: 0,
            pre_pmove_event_sequence: 0,
            apos,
            rest_until_ms: level_time.saturating_add(REST_RETURN_MS),
        }
    }

    fn centerangles(&self) -> Vec3 {
        Vec3::new(
            angle_normalize_180(self.angles.x),
            angle_normalize_180(self.angles.y),
            angle_normalize_180(self.angles.z),
        )
    }

    /// `clamp_hweapontofirearc`: the rest pose (spawn angles, pitch inside the vertical arc).
    fn rest_angles(&self) -> Vec3 {
        let mut a = self.angles;
        if a.x < 0.0 && a.x < -self.varc {
            a.x = -self.varc;
        }
        if a.x > 0.0 && a.x > self.varc / 2.0 {
            a.x = self.varc / 2.0;
        }
        a
    }

    /// `mg42_track`: slew from the current angles to `target` over the next [`TRACK_MS`].
    fn slew_to(&mut self, target: Vec3, level_time: i32) {
        let base = evaluate(&self.apos, level_time);
        let diff = target - base;
        let mut delta = Vec3::new(
            angle_normalize_180(diff.x),
            angle_normalize_180(diff.y),
            angle_normalize_180(diff.z),
        ) * (1000.0 / TRACK_MS as f32);
        snap_vector(&mut delta);
        if !base.is_finite() || !delta.is_finite() {
            self.apos = stationary(self.angles);
            self.apos.tr_type = TrajectoryType::LinearStop;
            self.apos.tr_type_raw = TrajectoryType::LinearStop as i32;
            return;
        }
        self.apos.tr_base = base;
        self.apos.tr_delta = delta;
        self.apos.tr_time = level_time;
        self.apos.tr_duration = TRACK_MS;
    }

    /// World-space gun trigger box.
    fn gun_box(&self) -> (Vec3, Vec3) {
        (self.origin + GUN_MINS, self.origin + GUN_MAXS)
    }

    /// World-space tripod box (`None` without a tripod).
    fn base_box(&self) -> Option<(Vec3, Vec3)> {
        self.base_entity
            .map(|_| (self.base_origin + BASE_MINS, self.base_origin + BASE_MAXS))
    }

    fn linked_base(&self) -> Option<LinkedEntity> {
        self.base_entity.map(|ent| {
            LinkedEntity::with_world_bounds(
                ent,
                self.base_origin,
                Vec3::ZERO,
                BASE_MINS,
                BASE_MAXS,
                CONTENTS_SOLID,
                None,
                ENTITYNUM_NONE,
            )
        })
    }

    /// Entity the gun's own traces ignore (`mg42BaseEnt`).
    fn trace_pass(&self) -> i32 {
        self.base_entity.unwrap_or(self.gun_entity)
    }

    fn can_team_use(&self, team: EntityTeam) -> bool {
        self.team == EntityTeam::Neutral || self.team == team
    }
}

/// All emplacements of the current map.
#[derive(Debug, Clone, Default)]
pub(super) struct Mg42State {
    guns: Vec<Mg42>,
    gun_model: i32,
    base_model: i32,
}

impl Mg42State {
    fn index_of_gunner(&self, client_num: i32) -> Option<usize> {
        self.guns.iter().position(|g| g.gunner == Some(client_num))
    }

    fn index_of_entity(&self, entity_num: i32) -> Option<usize> {
        if !(MG42_ENTITY_BASE..MG42_ENTITY_END).contains(&entity_num) {
            return None;
        }
        let idx = usize::try_from((entity_num - MG42_ENTITY_BASE) / 2).ok()?;
        self.guns
            .get(idx)
            .filter(|g| g.gun_entity == entity_num || g.base_entity == Some(entity_num))
            .map(|_| idx)
    }

    /// Networked gun and tripod entities.
    fn entity_states(&self) -> Vec<EntityState> {
        let mut out = Vec::with_capacity(self.guns.len() * 2);
        for g in &self.guns {
            let mut gun = EntityState {
                number: g.gun_entity,
                e_type: ET_MG42_BARREL,
                modelindex: self.gun_model,
                other_entity_num: g.gunner.unwrap_or(g.gun_entity),
                frame: if g.destroyed { 2 } else { 0 },
                e_flags: if g.destroyed { EF_SMOKING } else { 0 },
                dmg_flags: HINT_MG42,
                on_fire_start: i32::from(g.high),
                ..Default::default()
            };
            gun.pos = stationary(g.origin);
            gun.apos = g.apos;
            gun.origin = g.origin;
            gun.angles = g.angles;
            gun.angles2 = g.angles;
            gun.origin2 = Vec3::new(g.harc, g.varc, 0.0);
            out.push(gun);
            if let Some(base_ent) = g.base_entity {
                let mut base = EntityState {
                    number: base_ent,
                    e_type: ET_GENERAL,
                    modelindex: self.base_model,
                    solid: encode_box_solid(BASE_MINS, BASE_MAXS),
                    dmg_flags: HINT_MG42,
                    ..Default::default()
                };
                base.pos = stationary(g.base_origin);
                base.apos = stationary(g.angles);
                base.origin = g.base_origin;
                base.angles = g.angles;
                out.push(base);
            }
        }
        out
    }
}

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
        self.mg42.gun_model = model_index(engine, MG42_GUN_MODEL);
        self.mg42.base_model = model_index(engine, MG42_BASE_MODEL);
        for (idx, def) in defs.iter().take(MAX_MG42S).enumerate() {
            let gun = Mg42::from_spawn(idx, def, level_time);
            if let Some(linked) = gun.linked_base() {
                engine.link_entity(linked);
            }
            self.mg42.guns.push(gun);
        }
        tracing::info!(
            count = self.mg42.guns.len(),
            "spawned misc_mg42 emplacements"
        );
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
        self.mg42.entity_states()
    }

    /// MG42 entities for the interest engine (never LOS-hidden; distance-culled like props).
    pub(super) fn mg42_tracked_entities(&self) -> Vec<TrackedEntity> {
        self.mg42
            .entity_states()
            .into_iter()
            .map(|es| {
                let (mins, maxs) = if es.e_type == ET_MG42_BARREL {
                    (GUN_MINS, GUN_MAXS)
                } else {
                    (BASE_MINS, BASE_MAXS)
                };
                TrackedEntity::new(es, EntityTeam::Neutral, false, mins, maxs)
            })
            .collect()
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
        let (gun_angles, gun_origin, gun_entity, pre_seq) = {
            let g = &self.mg42.guns[idx];
            (
                evaluate(&g.apos, level_time),
                g.origin,
                g.gun_entity,
                g.pre_pmove_event_sequence,
            )
        };
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        let (forward, _, _) = angle_vectors(gun_angles);
        let mut point = gun_origin - forward * GUNNER_BACK_OFFSET;
        point.z = p.pm_ps.origin.z;
        snap_vector(&mut point);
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
            if g.destroyed {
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
