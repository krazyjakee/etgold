//! `misc_mg42` spawn definitions, entity-lump parsing, emplacement state, and wire serialization.

use std::collections::HashMap;

use etgold_net::{EntityState, Trajectory, TrajectoryType};
use etgold_physics::bg_rules::angle_normalize_180;
use etgold_physics::{CONTENTS_SOLID, ENTITYNUM_NONE, LinkedEntity, snap_vector};
use glam::Vec3;

use crate::interest::EntityTeam;
use crate::vehicles::{
    VEHICLE_ENTITY_BASE, encode_box_solid, parse_entity_blocks, parse_team, parse_vec3,
};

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

/// `mg42_track` / `mg42_think` slew window (ms).
const TRACK_MS: i32 = 50;
/// The unmanned gun swings back to rest for this long after release (`timestamp`).
pub(super) const REST_RETURN_MS: i32 = 1_000;

const ET_GENERAL: i32 = 0;
/// `ET_MG42_BARREL` (ET:Legacy / ETGold Native numbering).
pub(super) const ET_MG42_BARREL: i32 = 44;
/// `EF_SMOKING`: destroyed guns smoke.
const EF_SMOKING: i32 = 0x0000_2000;
pub(super) const HINT_MG42: i32 = 8;

/// Stock pak0 gun model (`mg42_spawn`).
pub const MG42_GUN_MODEL: &str = "models/multiplayer/mg42/mg42.md3";
/// Stock pak0 tripod model (`mg42_spawn`; pak0 ships it as `.mdc`, loaded by fallback).
pub const MG42_BASE_MODEL: &str = "models/mapobjects/weapons/mg42b.md3";

/// Gun trigger box (`mg42_spawn`).
pub(super) const GUN_MINS: Vec3 = Vec3::new(-24.0, -24.0, -8.0);
pub(super) const GUN_MAXS: Vec3 = Vec3::new(24.0, 24.0, 48.0);
/// Tripod solid box (`mg42_spawn`).
pub(super) const BASE_MINS: Vec3 = Vec3::new(-8.0, -8.0, -8.0);
pub(super) const BASE_MAXS: Vec3 = Vec3::new(8.0, 8.0, 48.0);

/// One `misc_mg42` parsed from the entity lump.
#[derive(Debug, Clone, PartialEq)]
pub struct Mg42SpawnDef {
    /// Named map object, for construction script visibility.
    pub targetname: String,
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
            targetname: props
                .get("targetname")
                .map_or_else(String::new, |s| s.to_ascii_lowercase()),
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

/// `BG_EvaluateTrajectory` for the stationary / `TR_LINEAR_STOP` angle trajectories used here.
pub(super) fn evaluate(tr: &Trajectory, at: i32) -> Vec3 {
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
    pub(super) gate: Option<crate::objectives::ConstructionGate>,
    pub(super) visible: bool,
    pub(super) gun_entity: i32,
    pub(super) base_entity: Option<i32>,
    /// Gun origin (`s.pos.trBase`, map origin + 24).
    pub(super) origin: Vec3,
    /// Tripod origin (map origin - 24).
    pub(super) base_origin: Vec3,
    /// Spawn angles (`s.angles`): the arc centre.
    pub(super) angles: Vec3,
    pub(super) harc: f32,
    pub(super) varc: f32,
    pub(super) high: bool,
    pub(super) team: EntityTeam,
    pub(super) max_health: i32,
    /// Damage pool (the tripod's `health`).
    pub(super) health: i32,
    /// Repair progress of a destroyed gun (the gun's `health`, `0..=255`).
    pub(super) repair: i32,
    /// `s.frame == 2`: destroyed, waiting for an engineer.
    pub(super) destroyed: bool,
    /// `r.ownerNum` while manned.
    pub(super) gunner: Option<i32>,
    /// Where the gunner mounted (`TargetAngles`), restored when dismounting into solid.
    pub(super) mount_origin: Vec3,
    /// `mg42weapHeat`.
    pub(super) heat: f32,
    /// Gun's `backupWeaponTime` (overheat lockout survives dismounting).
    pub(super) backup_weapon_time: i32,
    /// Gunner's own `backupWeaponTime`, restored on dismount.
    pub(super) gunner_backup_weapon_time: i32,
    /// Gunner `event_sequence` before the current command's pmove.
    pub(super) pre_pmove_event_sequence: i32,
    /// `s.apos`.
    pub(super) apos: Trajectory,
    /// `timestamp`: swing back to rest until then.
    pub(super) rest_until_ms: i32,
}

impl Mg42 {
    pub(super) fn from_spawn(index: usize, def: &Mg42SpawnDef, level_time: i32) -> Self {
        let gun_entity = MG42_ENTITY_BASE + 2 * index as i32;
        let mut apos = stationary(def.angles);
        apos.tr_type = TrajectoryType::LinearStop;
        apos.tr_type_raw = TrajectoryType::LinearStop as i32;
        Self {
            gate: None,
            visible: true,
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

    pub(super) fn centerangles(&self) -> Vec3 {
        Vec3::new(
            angle_normalize_180(self.angles.x),
            angle_normalize_180(self.angles.y),
            angle_normalize_180(self.angles.z),
        )
    }

    /// `clamp_hweapontofirearc`: the rest pose (spawn angles, pitch inside the vertical arc).
    pub(super) fn rest_angles(&self) -> Vec3 {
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
    pub(super) fn slew_to(&mut self, target: Vec3, level_time: i32) {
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
    pub(super) fn gun_box(&self) -> (Vec3, Vec3) {
        (self.origin + GUN_MINS, self.origin + GUN_MAXS)
    }

    /// World-space tripod box (`None` without a tripod).
    pub(super) fn base_box(&self) -> Option<(Vec3, Vec3)> {
        self.base_entity
            .map(|_| (self.base_origin + BASE_MINS, self.base_origin + BASE_MAXS))
    }

    pub(super) fn linked_base(&self) -> Option<LinkedEntity> {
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
    pub(super) fn trace_pass(&self) -> i32 {
        self.base_entity.unwrap_or(self.gun_entity)
    }

    pub(super) fn can_team_use(&self, team: EntityTeam) -> bool {
        self.team == EntityTeam::Neutral || self.team == team
    }
}

/// All emplacements of the current map.
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct Mg42State {
    pub(super) guns: Vec<Mg42>,
    pub(super) gun_model: i32,
    pub(super) base_model: i32,
}

impl Mg42State {
    pub(super) fn index_of_gunner(&self, client_num: i32) -> Option<usize> {
        self.guns.iter().position(|g| g.gunner == Some(client_num))
    }

    pub(super) fn index_of_entity(&self, entity_num: i32) -> Option<usize> {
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
    pub(super) fn entity_states(&self) -> Vec<EntityState> {
        let mut out = Vec::with_capacity(self.guns.len() * 2);
        for g in self.guns.iter().filter(|g| g.visible) {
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
