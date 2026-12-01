//! Continuous per-entity VFX driven by the interpolated snapshot every frame (ET:Legacy
//! `CG_AddCEntity` effects that have no event):
//!
//! - `ET_MISSILE` `WP_SMOKE_BOMB` (`effect1Time` = current cloud radius): Covert Ops smoke
//!   (`CG_RenderSmokeGrenadeSmoke`) with a matching tactical [`ActiveSmokePlume`];
//! - `WP_SMOKE_MARKER` canisters: red (Axis) / blue (Allies) marker smoke (`CG_PyroSmokeTrail`);
//! - rockets, mortar shells, `ET_FLAMEBARREL` and `ET_RAMJET`: flight smoke / fire trails
//!   (`CG_RocketTrail`), bubbles under water (`CG_BubbleTrail`), rocket dlights
//!   (`missileDlight`; the dynamite fuse light lives in `bridge::world`);
//! - `ET_SMOKER` / `ET_FIRE_COLUMN_SMOKE` (`CG_Smoker` / `CG_ParticleSmoke`), `EF_SMOKING`
//!   puffs and `EF_SMOKINGBLACK` burning-wreck smoke ([`SmokeKind::BurningTank`]);
//! - `ET_FLAMETHROWER_CHUNK` fireballs and lingering surface fire with scorch marks, the
//!   continuous `EF_FIRING` flamethrower stream, and burning players
//!   (`onFireStart <= cg.time < onFireEnd`), all lit by flamethrower dlights
//!   (`cg_flamethrower.c`: radius 320, `1.0 0.6 0.2`).

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};
use etgold_cgame::{CGameModule, InterpolatedEntity};
use etgold_models::WeaponFile;
use etgold_net::TrajectoryType;
use etgold_physics::ClipMap;
use etgold_physics::contents::{CONTENTS_WATER, MASK_SHOT, MASK_WATER};

use crate::bridge::ClientGameSession;
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource};
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::MapCollision;
use crate::render::weapons::{MuzzleAnchors, WeaponAssetCache};
use crate::vfx::arty_flight::{ArtyFlights, ShellView};
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::effects::tint_value;
use crate::vfx::lights::{CombatLightKind, SpawnCombatLightEvent};
use crate::vfx::particles::{EphemeralVfx, SmokeKind, VfxEffectPresets, VfxQuality};
use crate::vfx::pyro_smoke::{pyro_rate_for_speed, pyro_streak};
use crate::vfx::smoke::{
    ActiveSmokePlume, COVERT_SMOKE_DEFAULT_RADIUS, COVERT_SMOKE_FADE_OUT_SEC, smoke_pvs_cluster,
    spawn_smoke_plume_with,
};
use crate::vfx::{et_dir_to_bevy, et_pos_to_bevy};

const ET_PLAYER: i32 = 1;
const ET_MISSILE: i32 = 3;
const ET_FLAMEBARREL: i32 = 21;
const ET_FIRE_COLUMN_SMOKE: i32 = 24;
const ET_RAMJET: i32 = 25;
const ET_FLAMETHROWER_CHUNK: i32 = 26;
const ET_CORPSE: i32 = 41;
const ET_SMOKER: i32 = 42;

const EF_DEAD: i32 = 0x0000_0001;
const EF_CROUCHING: i32 = 0x0000_0010;
const EF_MG42_ACTIVE: i32 = 0x0000_0020;
const EF_FIRING: i32 = 0x0000_0080;
const EF_SMOKINGBLACK: i32 = 0x0000_0800;
const EF_SMOKING: i32 = 0x0000_2000;
const EF_MOUNTEDTANK: i32 = 0x0000_8000;
const EF_ZOOMING: i32 = 0x0004_0000;
const EF_PRONE: i32 = 0x0008_0000;
const EF_PRONE_MOVING: i32 = 0x0010_0000;
const EF_AAGUN_ACTIVE: i32 = 0x0040_0000;

/// Flags that prevent any held flamethrower rendering (`CG_AddPlayerWeapon` early returns, #401).
const EF_FLAMETHROWER_HIDDEN: i32 =
    EF_DEAD | EF_ZOOMING | EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK;

/// `PW_INVULNERABLE` powerup index (`cg_players.c:51`).
const PW_INVULNERABLE: usize = 1;
/// Duration (ms) of a local player's burning visual (`cg_players.c:62`: `onFireStart + 2000`).
const LOCAL_ON_FIRE_DURATION_MS: i32 = 2000;

// Internal (ET:Legacy) `weapon_t` numbers.
const WP_GRENADE_LAUNCHER: i32 = 4;
const WP_PANZERFAUST: i32 = 5;
const WP_FLAMETHROWER: i32 = 6;
const WP_GRENADE_PINEAPPLE: i32 = 9;
const WP_ARTY: i32 = 13;
const WP_DYNAMITE: i32 = 15;
const WP_MAPMORTAR: i32 = 17;
const WP_SMOKE_MARKER: i32 = 22;
const WP_LANDMINE: i32 = 26;
const WP_SMOKE_BOMB: i32 = 29;
const WP_MORTAR: i32 = 34;
const WP_GPG40: i32 = 37;
const WP_M7: i32 = 38;
const WP_MORTAR_SET: i32 = 43;
const WP_MORTAR2: i32 = 51;
const WP_MORTAR2_SET: i32 = 52;
const WP_BAZOOKA: i32 = 53;

/// `TEAM_ALLIES`.
const TEAM_ALLIES: i32 = 2;

/// Triggered `WP_LANDMINE` (`effect1Time == 2`) warning smoke burst duration (ms,
/// `cg_weapons.c:478`).
const LANDMINE_WARNING_SMOKE_MS: i32 = 1000;

/// `SMOKEBOMB_STARTRADIUS`: the canister only smokes once its radius grows past this.
const SMOKEBOMB_START_RADIUS: i32 = 16;
/// Fraction of the `effect1Time` sprite radius that is opaque enough to block sight.
const SMOKEBOMB_OCCLUSION_RATIO: f32 = 0.75;
/// Flamethrower stream reach (`FLAME_START_SPEED * FLAME_LIFETIME` order of magnitude).
const FLAME_RANGE: f32 = 640.0;
/// Flamethrower stream particle speed (units / second).
const FLAME_SPEED: f32 = 600.0;
/// Flamethrower / burning dlight (`cg_flamethrower.c`: radius 320, `1.0 0.603922 0.207843`).
const FLAME_LIGHT_RANGE: f32 = 320.0;
/// Seconds between dlight refreshes of a continuous source.
const LIGHT_REFRESH_SEC: f32 = 0.1;

/// Kind of continuous effect attached to an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityFxKind {
    CovertSmoke,
    MarkerSmoke,
    RocketTrail,
    BarrelFire,
    Bubbles,
    Smoker,
    Smoking,
    BurningWreck,
    FlameChunk,
    FlameStream,
    BodyFire,
    BodySmoke,
}

/// One continuous effect an entity wants this frame (Bevy space).
#[derive(Debug, Clone, PartialEq)]
pub struct FxDesire {
    pub kind: EntityFxKind,
    pub pos: Vec3,
    /// Emission direction (jets) or drift velocity (smoke / fire).
    pub dir: Vec3,
    /// Particles per second (`0` for plume-driven smoke).
    pub rate: f32,
    pub tint: Color,
    pub size: f32,
    /// End-of-life diameter ([`EntityFxKind::Smoker`]; `size` is the spawn diameter).
    pub size_end: f32,
    /// Per-particle velocity jitter added to `dir` (`crandom()` half-ranges, Bevy space).
    pub spread: Vec3,
    pub life: f32,
    /// Lifetime fraction after which the particle fades out ([`EntityFxKind::Smoker`]).
    pub fade: f32,
    /// Tactical smoke occlusion radius ([`EntityFxKind::CovertSmoke`]).
    pub radius: f32,
    pub light: Option<(CombatLightKind, Color, f32, f32)>,
}

impl FxDesire {
    fn new(kind: EntityFxKind, pos: Vec3) -> Self {
        Self {
            kind,
            pos,
            dir: Vec3::ZERO,
            rate: 0.0,
            tint: Color::WHITE,
            size: 16.0,
            size_end: 16.0,
            spread: Vec3::ZERO,
            life: 1.0,
            fade: 0.0,
            radius: 0.0,
            light: None,
        }
    }
}

/// Longest `target_smoke` puff life honoured (seconds); also how long a retired smoker lingers.
const SMOKER_MAX_LIFE_SECS: f32 = 20.0;

/// `CG_Smoker` -> `CG_ParticleSmoke` (`cg_particles.c`) for one `ET_SMOKER` entity
/// (`SP_target_smoke`): a puff every `constantLight` ms living `time` ms, fading out from
/// `time2` ms, sized and moving per `density`:
///
/// - `1` / custom `shader` (`modelindex2`): fixed 8-unit `smokePuff` (custom shaders fall back
///   to it), rising 5 u/s (`density 1`) or spreading along `origin2` at `angles2[2]` u/s;
/// - `2`: 4 -> 8 `smokePuff` rising 5 u/s;
/// - `3` (cannon): fixed ~40-unit `smokePuffdirty` blown 128 u/s along `origin2`;
/// - `4` (`spawnflags 2`, white): `angles2[0]` -> `angles2[1]` `GREY75` `smokePuff`;
/// - `5` (gas): `angles2` mustard puffs drifting 32 u/s along `origin2`;
/// - otherwise (black): `angles2` `smokePuffblack1-5`.
///
/// Except for 1-3 / 5, puffs drift `origin2` (the normal, or the vector to `target`) plus
/// `crandom() * startSize` sideways and rise `angles2[2]` (`wait`, default 50) u/s; `frame == 1`
/// reverses the vertical motion. Sizes are ET half-extents, doubled into Hanabi diameters.
fn smoker_desire(s: &etgold_net::EntityState, pos: Vec3) -> FxDesire {
    let dir = s.origin2;
    let custom_shader = s.modelindex2 != 0;
    // (start, end half-size, ET velocity, ET crandom half-range, tint).
    let (start, end, vel, jitter, tint) = match s.density {
        1 => (
            8.0,
            8.0,
            glam::Vec3::Z * 5.0,
            glam::Vec3::ZERO,
            Color::WHITE,
        ),
        2 => (
            4.0,
            8.0,
            glam::Vec3::Z * 5.0,
            glam::Vec3::ZERO,
            Color::WHITE,
        ),
        3 => (
            40.0,
            40.0,
            glam::Vec3::new(dir.x * 128.0, dir.y * 128.0, 15.0),
            glam::Vec3::new(64.0, 64.0, 16.0),
            // `smokepuff_d.tga` is a dirty brown version of `smokepuff.tga`.
            Color::srgb(0.24, 0.2, 0.17),
        ),
        5 => (
            s.angles2.x,
            s.angles2.y,
            glam::Vec3::new(dir.x * 32.0, dir.y * 32.0, 4.0),
            glam::Vec3::new(16.0, 16.0, 2.0),
            Color::srgba(0.42, 0.33, 0.19, 0.75),
        ),
        density => {
            let (start, end, tint) = if custom_shader {
                (8.0, 8.0, Color::WHITE)
            } else if density == 4 {
                // `GREY75`: `0.25 * 4096 / distance` clamped to 0.5 (the near-field value).
                (s.angles2.x, s.angles2.y, Color::srgb(0.5, 0.5, 0.5))
            } else {
                // `smokepuffblack*.tga`: the `smokepuff` alpha mask with black texels.
                (s.angles2.x, s.angles2.y, Color::BLACK)
            };
            (
                start,
                end,
                glam::Vec3::new(dir.x, dir.y, s.angles2.z),
                glam::Vec3::new(start, start, 0.0),
                tint,
            )
        }
    };
    let vel = if s.frame == 1 {
        glam::Vec3::new(vel.x, vel.y, -vel.z)
    } else {
        vel
    };
    let sanitize = |v: f32, max: f32| {
        if v.is_finite() {
            v.clamp(0.0, max)
        } else {
            0.0
        }
    };
    let life_ms = s.time.max(1);
    let mut d = FxDesire::new(EntityFxKind::Smoker, pos);
    d.rate = (1000.0 / s.constant_light.max(16) as f32).min(60.0);
    d.life = (life_ms as f32 / 1000.0).clamp(0.05, SMOKER_MAX_LIFE_SECS);
    d.fade = (s.time2.max(0) as f32 / life_ms as f32).clamp(0.0, 1.0);
    d.size = sanitize(start, 1024.0) * 2.0;
    d.size_end = sanitize(end, 1024.0) * 2.0;
    let finite = |v: glam::Vec3| {
        if v.is_finite() {
            v.clamp_length_max(4096.0)
        } else {
            glam::Vec3::ZERO
        }
    };
    d.dir = et_dir_to_bevy(finite(vel));
    let jitter = finite(jitter);
    d.spread = Vec3::new(jitter.x, jitter.z, jitter.y);
    d.tint = tint;
    d
}

fn flame_light() -> (CombatLightKind, Color, f32, f32) {
    (
        CombatLightKind::Flamethrower,
        Color::srgb(1.0, 0.604, 0.208),
        70_000.0,
        FLAME_LIGHT_RANGE,
    )
}

fn point_contents(clip: Option<&ClipMap>, p: glam::Vec3) -> u32 {
    clip.map_or(0, |c| c.point_contents(p, 0))
}

/// Supported `.weap` `missileTrailFunc` values (`CG_RW_ParseClient`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MissileTrailFunc {
    /// `CG_GrenadeTrail`: light flight smoke in air, bubbles in water.
    GrenadeTrail,
    /// `CG_RocketTrail`: heavy rocket exhaust in air, bubbles in water.
    RocketTrail,
    /// `CG_PyroSmokeTrail`: team-colored marker smoke (or 1 s warning smoke on triggered
    /// `WP_LANDMINE`).
    PyroSmokeTrail,
    /// `CG_DynamiteTrail`: forced fuse dynamic light (driven by `bridge::world`).
    DynamiteTrail,
}

impl MissileTrailFunc {
    /// Parses a `.weap` `missileTrailFunc` string (case-insensitive, matching `Q_stricmp`).
    #[must_use]
    pub fn parse(name: Option<&str>) -> Option<Self> {
        let name = name?.trim();
        if name.eq_ignore_ascii_case("GrenadeTrail") {
            Some(Self::GrenadeTrail)
        } else if name.eq_ignore_ascii_case("RocketTrail") {
            Some(Self::RocketTrail)
        } else if name.eq_ignore_ascii_case("PyroSmokeTrail") {
            Some(Self::PyroSmokeTrail)
        } else if name.eq_ignore_ascii_case("DynamiteTrail") {
            Some(Self::DynamiteTrail)
        } else {
            None
        }
    }

    /// Stock `missileTrailFunc` default when no `.weap` file is available.
    #[must_use]
    pub const fn stock_default(weapon: i32) -> Option<Self> {
        match weapon {
            WP_PANZERFAUST | WP_BAZOOKA => Some(Self::RocketTrail),
            WP_GRENADE_LAUNCHER | WP_GRENADE_PINEAPPLE | WP_MAPMORTAR | WP_SMOKE_BOMB
            | WP_MORTAR | WP_GPG40 | WP_M7 | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET => {
                Some(Self::GrenadeTrail)
            }
            WP_ARTY | WP_SMOKE_MARKER | WP_LANDMINE => Some(Self::PyroSmokeTrail),
            WP_DYNAMITE => Some(Self::DynamiteTrail),
            _ => None,
        }
    }

    /// Resolves the active trail function from `weap` when available, else [`Self::stock_default`].
    #[must_use]
    pub fn resolve(weapon: i32, weap: Option<&WeaponFile>) -> Option<Self> {
        match weap {
            Some(file) => Self::parse(file.missile_trail_func.as_deref()),
            None => Self::stock_default(weapon),
        }
    }
}

/// Projectile dynamic light `(kind, color, intensity, range)` from `.weap` `missileDlight` /
/// `missileDlightColor` (`CG_Missile`, `cg_ents.c:1271-1276`), falling back to stock rocket
/// defaults when no `.weap` file is available.
#[must_use]
pub fn missile_dlight_spec(
    weapon: i32,
    weap: Option<&WeaponFile>,
) -> Option<(CombatLightKind, Color, f32, f32)> {
    match weap {
        Some(file) => {
            let radius = file.missile_dlight?;
            if !radius.is_finite() || radius <= 0.0 {
                return None;
            }
            let [r, g, b] = file.missile_dlight_color?;
            if !r.is_finite()
                || !g.is_finite()
                || !b.is_finite()
                || (r <= 0.0 && g <= 0.0 && b <= 0.0)
            {
                return None;
            }
            let intensity = 60_000.0 * (radius / 200.0).clamp(0.25, 4.0);
            Some((
                CombatLightKind::Rocket,
                Color::srgb(r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)),
                intensity,
                radius,
            ))
        }
        None if matches!(weapon, WP_PANZERFAUST | WP_BAZOOKA) => Some((
            CombatLightKind::Rocket,
            Color::srgb(0.75, 0.3, 0.0),
            60_000.0,
            200.0,
        )),
        None => None,
    }
}

/// Whether a triggered `WP_LANDMINE` (`effect1Time == 2`) is within its 1-second
/// `CG_PyroSmokeTrail` warning smoke burst window (`cg_weapons.c:456-481`).
#[must_use]
pub fn landmine_warning_smoke_active(
    effect1_time: i32,
    trigger_ms: Option<i32>,
    cg_time: i32,
) -> bool {
    if effect1_time != 2 {
        return false;
    }
    match trigger_ms {
        Some(start) => (0..=LANDMINE_WARNING_SMOKE_MS).contains(&cg_time.wrapping_sub(start)),
        None => true,
    }
}

/// `CG_EntOnFire`: not invulnerable and `onFireStart != 0 && onFireStart < cg.time < onFireEnd`.
#[must_use]
pub const fn entity_on_fire(state: &etgold_net::EntityState, cg_time: i32) -> bool {
    (state.powerups & (1 << PW_INVULNERABLE)) == 0
        && state.on_fire_start != 0
        && state.on_fire_start < cg_time
        && cg_time < state.on_fire_end
}

/// Continuous effects `ent` wants at `cg_time` (the `CG_AddCEntity` effect dispatch), appended
/// into `out` using stock weapon defaults.
pub fn entity_fx_desires(
    ent: &InterpolatedEntity,
    cg_time: i32,
    clip: Option<&ClipMap>,
    out: &mut Vec<FxDesire>,
) {
    entity_fx_desires_with_weap(ent, cg_time, clip, None, None, out);
}

/// Continuous effects `ent` wants at `cg_time`, honoring `.weap` `missileTrailFunc`,
/// `missileDlight` / `missileDlightColor`, and triggered `WP_LANDMINE` smoke timing.
pub fn entity_fx_desires_with_weap(
    ent: &InterpolatedEntity,
    cg_time: i32,
    clip: Option<&ClipMap>,
    weap: Option<&WeaponFile>,
    landmine_trigger_ms: Option<i32>,
    out: &mut Vec<FxDesire>,
) {
    entity_fx_desires_full(ent, cg_time, clip, weap, landmine_trigger_ms, None, out);
}

/// Continuous effects `ent` wants at `cg_time`, with optional `flame_loaded` ammo knowledge for
/// the local player's flamethrower pilot light (`cg_weapons.c:2651`, #401).
pub fn entity_fx_desires_full(
    ent: &InterpolatedEntity,
    cg_time: i32,
    clip: Option<&ClipMap>,
    weap: Option<&WeaponFile>,
    landmine_trigger_ms: Option<i32>,
    flame_loaded: Option<bool>,
    out: &mut Vec<FxDesire>,
) {
    let s = &ent.state;
    let pos = et_pos_to_bevy(ent.origin);
    let moving = s.pos.tr_type != TrajectoryType::Stationary;

    match ent.e_type {
        ET_MISSILE | ET_FLAMEBARREL | ET_RAMJET => {
            let weapon = ent.weapon;
            let mut missile_light = (ent.e_type == ET_MISSILE)
                .then(|| missile_dlight_spec(weapon, weap))
                .flatten();
            if ent.e_type == ET_MISSILE
                && weapon == WP_SMOKE_BOMB
                && s.effect1_time > SMOKEBOMB_START_RADIUS
            {
                // Sprites start 32 units above the canister (`origin2[2] += 32`).
                let mut d = FxDesire::new(EntityFxKind::CovertSmoke, pos + Vec3::Y * 32.0);
                d.radius = (s.effect1_time as f32 * SMOKEBOMB_OCCLUSION_RATIO).min(480.0);
                d.light = missile_light.take();
                out.push(d);
            } else {
                let trail = if ent.e_type != ET_MISSILE {
                    Some(MissileTrailFunc::RocketTrail)
                } else {
                    MissileTrailFunc::resolve(weapon, weap)
                };
                match trail {
                    Some(MissileTrailFunc::PyroSmokeTrail) => {
                        let is_landmine = ent.e_type == ET_MISSILE && weapon == WP_LANDMINE;
                        if !is_landmine
                            || landmine_warning_smoke_active(
                                s.effect1_time,
                                landmine_trigger_ms,
                                cg_time,
                            )
                        {
                            // `CG_PyroSmokeTrail` (`vfx::pyro_smoke`): a puff every 30 ms along
                            // the path (more for fast trails so they stay continuous), 25-135
                            // radius, 4.8-7.6 s, tinted team colour -> white at 0.5 alpha, wind
                            // drift (scaled 45 vs 65 for triggered `WP_LANDMINE`). Flying
                            // trails use slimmer puffs than a resting canister's plume.
                            let mut d = FxDesire::new(EntityFxKind::MarkerSmoke, pos);
                            let speed = if moving { ent.velocity.length() } else { 0.0 };
                            d.rate = pyro_rate_for_speed(speed);
                            d.size = if is_landmine {
                                0.6
                            } else if moving {
                                0.55
                            } else {
                                1.0
                            };
                            d.life = 1.0;
                            d.dir = if is_landmine {
                                Vec3::new(12.5, 29.0, 4.2)
                            } else {
                                Vec3::new(18.0, 42.0, 6.0)
                            };
                            d.tint = if s.team_num == TEAM_ALLIES {
                                Color::srgba(0.5, 0.5, 1.0, 0.5)
                            } else {
                                Color::srgba(1.0, 0.5, 0.5, 0.5)
                            };
                            d.light = missile_light.take();
                            out.push(d);
                        }
                    }
                    Some(MissileTrailFunc::RocketTrail) => {
                        // `CG_RocketTrail` stops for stationary objects (except the ramjet).
                        if moving || ent.e_type == ET_RAMJET {
                            let contents = point_contents(clip, ent.origin);
                            if contents & MASK_WATER != 0 {
                                if contents & CONTENTS_WATER != 0 {
                                    let mut d = FxDesire::new(EntityFxKind::Bubbles, pos);
                                    d.rate = 40.0;
                                    d.light = missile_light.take();
                                    out.push(d);
                                }
                            } else {
                                let mut d = FxDesire::new(EntityFxKind::RocketTrail, pos);
                                d.rate = if ent.e_type == ET_FLAMEBARREL {
                                    33.0
                                } else {
                                    100.0
                                };
                                d.light = missile_light.take();
                                out.push(d);
                                if ent.e_type != ET_MISSILE {
                                    let mut f = FxDesire::new(EntityFxKind::BarrelFire, pos);
                                    f.rate = 30.0;
                                    f.size = 14.0;
                                    f.light = Some(flame_light());
                                    out.push(f);
                                }
                            }
                        }
                    }
                    Some(MissileTrailFunc::GrenadeTrail) => {
                        // `CG_GrenadeTrail` (`cg_weapons.c:663-745`): bubbles under water, light
                        // 1 s smoke ribbon in air, silent when stationary.
                        if moving {
                            let contents = point_contents(clip, ent.origin);
                            if contents & MASK_WATER != 0 {
                                if contents & CONTENTS_WATER != 0 {
                                    let mut d = FxDesire::new(EntityFxKind::Bubbles, pos);
                                    d.rate = 30.0;
                                    d.light = missile_light.take();
                                    out.push(d);
                                }
                            } else {
                                let mut d = FxDesire::new(EntityFxKind::Smoking, pos);
                                d.rate = 45.0;
                                d.size = 18.0;
                                d.life = 1.0;
                                d.dir = Vec3::Y * 4.0;
                                d.tint = Color::srgba(0.82, 0.82, 0.82, 0.3);
                                d.light = missile_light.take();
                                out.push(d);
                            }
                        }
                    }
                    Some(MissileTrailFunc::DynamiteTrail) | None => {}
                }
            }
        }
        ET_SMOKER | ET_FIRE_COLUMN_SMOKE => out.push(smoker_desire(s, pos)),
        ET_FLAMETHROWER_CHUNK => {
            let mut d = FxDesire::new(EntityFxKind::FlameChunk, pos);
            d.rate = 30.0;
            d.size = 18.0;
            d.dir = et_dir_to_bevy(ent.velocity) * 0.2;
            // Every third chunk carries the stream's dlight (the jet spawns dozens of chunks).
            if ent.number % 3 == 0 {
                d.light = Some(flame_light());
            }
            out.push(d);
        }
        _ => {}
    }

    let character = matches!(ent.e_type, ET_PLAYER | ET_CORPSE);
    if character && entity_on_fire(s, cg_time) {
        let mut fire = FxDesire::new(EntityFxKind::BodyFire, pos + Vec3::Y * 4.0);
        fire.rate = 55.0;
        fire.size = 22.0;
        fire.dir = Vec3::Y * 10.0;
        fire.light = Some(flame_light());
        out.push(fire);
        let mut smoke = FxDesire::new(EntityFxKind::BodySmoke, pos + Vec3::Y * 40.0);
        smoke.rate = 8.0;
        smoke.size = 36.0;
        smoke.life = 2.0;
        smoke.dir = Vec3::Y * 30.0;
        smoke.tint = Color::srgba(0.2, 0.19, 0.18, 0.6);
        out.push(smoke);
    }
    // `CG_AddPlayerWeapon` (`cg_weapons.c:2603-2664`, #401): gate flamethrower stream & firelight
    // against `EF_PRONE_MOVING`, mounted/zooming/dead flags, and `MASK_WATER`; show the idle
    // pilot flame when loaded and not firing.
    if ent.e_type == ET_PLAYER
        && ent.weapon == WP_FLAMETHROWER
        && ent.e_flags & EF_FLAMETHROWER_HIDDEN == 0
    {
        let nozzle_z = if ent.e_flags & EF_PRONE != 0 {
            8.0
        } else if ent.e_flags & EF_CROUCHING != 0 {
            16.0
        } else {
            40.0
        };
        let nozzle_et = ent.origin + glam::Vec3::Z * nozzle_z;
        let in_water = point_contents(clip, nozzle_et) & MASK_WATER != 0;
        let prone_moving = ent.e_flags & EF_PRONE_MOVING != 0;
        if !in_water && !prone_moving {
            if ent.e_flags & EF_FIRING != 0 {
                let mut d = FxDesire::new(EntityFxKind::FlameStream, pos + Vec3::Y * nozzle_z);
                let (pitch, yaw) = (ent.angles.x.to_radians(), ent.angles.y.to_radians());
                d.dir = et_dir_to_bevy(glam::Vec3::new(
                    pitch.cos() * yaw.cos(),
                    pitch.cos() * yaw.sin(),
                    -pitch.sin(),
                ));
                d.rate = 90.0;
                d.light = Some(flame_light());
                out.push(d);
            } else if flame_loaded.unwrap_or(true) {
                // `CG_FireFlameChunks(..., qfalse)`: small idle pilot flame at the nozzle.
                let mut pilot = FxDesire::new(EntityFxKind::FlameChunk, pos + Vec3::Y * nozzle_z);
                pilot.rate = 18.0;
                pilot.size = 4.5;
                pilot.dir = Vec3::Y * 8.0;
                out.push(pilot);
            }
        }
    }
    if ent.e_flags & EF_SMOKING != 0 && !out.iter().any(|d| d.kind == EntityFxKind::Smoking) {
        // `EF_SMOKING`: grey puffs every 100 ms, 15-25 wide, 1.5-2 s.
        let mut d = FxDesire::new(EntityFxKind::Smoking, pos);
        d.rate = 10.0;
        d.size = 20.0;
        d.life = 1.75;
        d.dir = Vec3::Y * 14.0;
        d.tint = Color::srgba(0.75, 0.75, 0.75, 0.4);
        out.push(d);
    } else if ent.e_flags & EF_SMOKINGBLACK != 0 {
        let mut d = FxDesire::new(EntityFxKind::BurningWreck, pos);
        d.light = Some((
            CombatLightKind::BurningTank,
            Color::srgb(1.0, 0.5, 0.15),
            30_000.0,
            220.0,
        ));
        out.push(d);
    }
}

/// Tracked emitter of one `(entity number, kind)`.
#[derive(Component, Debug, Clone, Copy)]
pub struct EntityFx {
    pub entity_num: i32,
    pub kind: EntityFxKind,
}

#[derive(Debug, Clone, Copy)]
struct Tracked {
    entity: Entity,
    next_light_secs: f64,
    next_linger_secs: f64,
}

/// Per-system state of [`sync_entity_fx_system`].
#[derive(Default)]
pub struct EntityFxState {
    tracked: HashMap<(i32, EntityFxKind), Tracked>,
    /// Flame chunks that already left a lingering fire / scorch mark.
    lingered: HashSet<i32>,
    /// First `cg.time` each triggered `WP_LANDMINE` (`effect1Time == 2`) started its 1 s warning
    /// smoke burst (`cent->miscTime` in `CG_PyroSmokeTrail`).
    landmine_triggered_ms: HashMap<i32, i32>,
    /// Next dlight refresh time (seconds) for `.weap`-lit missiles without an active particle
    /// trail emitter.
    standalone_lights: HashMap<i32, f64>,
    wanted: HashMap<(i32, EntityFxKind), FxDesire>,
    chunk_numbers: HashSet<i32>,
    seen_landmines: HashSet<i32>,
    seen_standalone_lights: HashSet<i32>,
    gone: Vec<(i32, EntityFxKind)>,
    desires: Vec<FxDesire>,
}

/// Builds the pseudo [`InterpolatedEntity`] for `cg.predictedPlayerEntity` from `ps`, including
/// burning timestamps (`cg_players.c:56-63`: `onFireStart` .. `onFireStart + 2000` when nonzero
/// and not `PW_INVULNERABLE`, #401).
#[must_use]
pub fn local_player_entity_from_ps(
    ps: &etgold_net::PlayerState,
    cg_time: i32,
) -> InterpolatedEntity {
    let invulnerable = ps.powerups[PW_INVULNERABLE] > cg_time;
    let (on_fire_start, on_fire_end) = if ps.on_fire_start != 0 && !invulnerable {
        (
            ps.on_fire_start,
            ps.on_fire_start.saturating_add(LOCAL_ON_FIRE_DURATION_MS),
        )
    } else {
        (0, 0)
    };
    let mut state = etgold_net::EntityState {
        number: ps.client_num,
        e_type: ET_PLAYER,
        e_flags: ps.e_flags,
        weapon: ps.weapon,
        on_fire_start,
        on_fire_end,
        powerups: if invulnerable {
            1 << PW_INVULNERABLE
        } else {
            0
        },
        ..Default::default()
    };
    state.origin = ps.origin;
    InterpolatedEntity {
        number: ps.client_num,
        e_type: ET_PLAYER,
        e_flags: ps.e_flags,
        origin: ps.origin,
        angles: ps.viewangles,
        velocity: ps.velocity,
        inline_model_index: None,
        model_index: 0,
        weapon: ps.weapon,
        client_num: ps.client_num,
        team_num: 0,
        teleported: false,
        state,
    }
}

/// Local player (`cg.predictedPlayerEntity`) as a pseudo entity, so their own flamethrower
/// stream, pilot light, and third-person burning are drawn too.
fn local_player_entity(session: &ClientGameSession, cg_time: i32) -> InterpolatedEntity {
    let ps = session.cgame.prediction.predicted_player_state();
    local_player_entity_from_ps(ps, cg_time)
}

fn effect_for(presets: &VfxEffectPresets, kind: EntityFxKind) -> Option<Handle<EffectAsset>> {
    let fx = &presets.fx;
    Some(match kind {
        EntityFxKind::CovertSmoke | EntityFxKind::BurningWreck => return None,
        EntityFxKind::Smoker => fx.smoker.clone(),
        EntityFxKind::MarkerSmoke => fx.pyro_smoke.clone(),
        EntityFxKind::Smoking | EntityFxKind::BodySmoke => fx.smoke_column.clone(),
        EntityFxKind::RocketTrail => fx.rocket_trail.clone(),
        EntityFxKind::BarrelFire | EntityFxKind::FlameChunk | EntityFxKind::BodyFire => {
            fx.fire.clone()
        }
        EntityFxKind::FlameStream => fx.flame_stream.clone(),
        EntityFxKind::Bubbles => fx.bubbles.clone(),
    })
}

/// Properties declared by the effect `d.kind` uses (see `vfx::effects`).
fn desire_properties(d: &FxDesire, stream_life: f32) -> EffectProperties {
    let props: Vec<(String, bevy_hanabi::Value)> = match d.kind {
        EntityFxKind::Smoker => vec![
            ("tint".to_owned(), tint_value(d.tint).into()),
            (
                "size_range".to_owned(),
                Vec2::new(d.size, d.size_end).into(),
            ),
            ("drift".to_owned(), d.dir.into()),
            ("spread".to_owned(), d.spread.into()),
            ("life".to_owned(), d.life.into()),
            ("fade".to_owned(), d.fade.into()),
        ],
        EntityFxKind::MarkerSmoke => vec![
            ("tint".to_owned(), tint_value(d.tint).into()),
            ("size".to_owned(), d.size.into()),
            ("drift".to_owned(), d.dir.into()),
            ("life".to_owned(), d.life.into()),
            ("streak".to_owned(), Vec3::ZERO.into()),
        ],
        EntityFxKind::Smoking | EntityFxKind::BodySmoke => vec![
            ("tint".to_owned(), tint_value(d.tint).into()),
            ("size".to_owned(), d.size.into()),
            ("drift".to_owned(), d.dir.into()),
            ("life".to_owned(), d.life.into()),
        ],
        EntityFxKind::BarrelFire | EntityFxKind::FlameChunk | EntityFxKind::BodyFire => vec![
            ("size".to_owned(), d.size.into()),
            ("drift".to_owned(), d.dir.into()),
        ],
        EntityFxKind::FlameStream => vec![
            ("speed".to_owned(), FLAME_SPEED.into()),
            ("life".to_owned(), stream_life.into()),
        ],
        EntityFxKind::CovertSmoke
        | EntityFxKind::BurningWreck
        | EntityFxKind::RocketTrail
        | EntityFxKind::Bubbles => Vec::new(),
    };
    EffectProperties::default().with_properties(props)
}

/// Distance the flamethrower stream travels before hitting the world (Z-up trace).
fn flame_reach(
    clip: Option<&ClipMap>,
    start: Vec3,
    dir: Vec3,
) -> (f32, Option<(glam::Vec3, glam::Vec3)>) {
    let Some(clip) = clip else {
        return (FLAME_RANGE, None);
    };
    let s = bevy_to_et_pos(start);
    let e = bevy_to_et_pos(start + dir.normalize_or(Vec3::Z) * FLAME_RANGE);
    let tr = clip.box_trace(s, e, glam::Vec3::ZERO, glam::Vec3::ZERO, 0, MASK_SHOT);
    if tr.fraction < 1.0 && !tr.start_solid {
        (
            FLAME_RANGE * tr.fraction,
            Some((tr.end_pos, tr.plane_normal)),
        )
    } else {
        (FLAME_RANGE, None)
    }
}

/// `Update`: spawns, moves and retires the continuous per-entity effects.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_entity_fx_system(
    mut commands: Commands,
    time: Res<Time>,
    session: Option<Res<ClientGameSession>>,
    presets: Option<Res<VfxEffectPresets>>,
    quality: Res<VfxQuality>,
    collision: Option<Res<MapCollision>>,
    anchors: Option<Res<MuzzleAnchors>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    (mut weapons, vfs): (
        Option<ResMut<WeaponAssetCache>>,
        Option<Res<MapVfsResource>>,
    ),
    mut lights: MessageWriter<SpawnCombatLightEvent>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    mut emitters: Query<(
        &mut Transform,
        Option<&mut EffectSpawner>,
        Option<&mut EffectProperties>,
        Option<&mut ActiveSmokePlume>,
    )>,
    lingering_fires: Query<(), With<LingeringFire>>,
    flights: Option<Res<ArtyFlights>>,
    mut state: Local<EntityFxState>,
) {
    let state = &mut *state;
    let mut lingering_count = lingering_fires.iter().count();
    let now = time.elapsed_secs_f64();
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    let (Some(session), Some(presets), true) = (session.as_deref(), presets.as_deref(), connected)
    else {
        for (_, t) in state.tracked.drain() {
            commands.entity(t.entity).try_despawn();
        }
        state.lingered.clear();
        state.landmine_triggered_ms.clear();
        state.standalone_lights.clear();
        state.wanted.clear();
        state.chunk_numbers.clear();
        state.seen_landmines.clear();
        state.seen_standalone_lights.clear();
        state.gone.clear();
        state.desires.clear();
        return;
    };
    if let (Some(cache), Some(vfs)) = (weapons.as_deref_mut(), vfs.as_deref()) {
        cache.sync_vfs(&vfs.vfs);
    }
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let cg_time = session.cgame.interpolator.cg_time();
    let density = quality.particle_density_scale();

    let ps = session.cgame.prediction.predicted_player_state();
    let snap_ps = session
        .cgame
        .interpolator
        .snap()
        .map_or(ps, |s| &s.player_state);
    let local_third_person = session.cgame.view.rendering_third_person(snap_ps);
    let flame_ammo_idx = etgold_physics::weapon_entry(WP_FLAMETHROWER).ammo_index as usize;
    let local_flame_loaded = ps
        .ammoclip
        .get(flame_ammo_idx)
        .is_some_and(|&clip_ammo| clip_ammo > 0);
    let local = local_player_entity(session, cg_time);
    state.wanted.clear();
    state.chunk_numbers.clear();
    state.seen_landmines.clear();
    state.seen_standalone_lights.clear();
    state.gone.clear();
    for (is_local, ent) in session
        .cgame
        .interpolated_entities()
        .iter()
        .map(|e| (false, e))
        .chain(std::iter::once((true, &local)))
    {
        // Incoming artillery: trail and light follow the shell's visual arc (`vfx::arty_flight`).
        let bent;
        let ent = match flights
            .as_deref()
            .map(|f| f.view_entity(ent, cg_time as f32))
        {
            Some(ShellView::Arc { pos, vel }) => {
                bent = InterpolatedEntity {
                    origin: pos,
                    velocity: vel,
                    ..ent.clone()
                };
                &bent
            }
            Some(ShellView::Pending) => continue,
            _ => ent,
        };
        if ent.e_type == ET_FLAMETHROWER_CHUNK {
            state.chunk_numbers.insert(ent.number);
        }
        let weap_assets = if ent.e_type == ET_MISSILE
            && let (Some(cache), Some(vfs)) = (weapons.as_deref_mut(), vfs.as_deref())
        {
            Some(cache.weapon(&vfs.vfs, ent.weapon))
        } else {
            None
        };
        let weap_file = weap_assets.as_deref().map(|w| &w.file);
        let landmine_trigger_ms = if ent.e_type == ET_MISSILE && ent.weapon == WP_LANDMINE {
            if ent.state.effect1_time == 2 {
                state.seen_landmines.insert(ent.number);
                let trigger = state
                    .landmine_triggered_ms
                    .entry(ent.number)
                    .or_insert(cg_time);
                if cg_time < *trigger {
                    *trigger = cg_time;
                }
                Some(*trigger)
            } else {
                state.landmine_triggered_ms.remove(&ent.number);
                None
            }
        } else {
            None
        };
        state.desires.clear();
        entity_fx_desires_full(
            ent,
            cg_time,
            clip,
            weap_file,
            landmine_trigger_ms,
            is_local.then_some(local_flame_loaded),
            &mut state.desires,
        );
        let has_emitted_light = state.desires.iter().any(|d| d.light.is_some());
        for mut d in state.desires.drain(..) {
            if is_local
                && !local_third_person
                && matches!(d.kind, EntityFxKind::BodyFire | EntityFxKind::BodySmoke)
            {
                continue;
            }
            let nozzle_fx = d.kind == EntityFxKind::FlameStream
                || (ent.e_type == ET_PLAYER && d.kind == EntityFxKind::FlameChunk);
            if nozzle_fx
                && let Some((p, dir)) = anchors.as_deref().and_then(|a| a.anchor(ent.number))
            {
                if point_contents(clip, bevy_to_et_pos(p)) & MASK_WATER != 0 {
                    continue;
                }
                d.pos = p;
                if d.kind == EntityFxKind::FlameStream {
                    d.dir = dir;
                }
            }
            state.wanted.insert((ent.number, d.kind), d);
        }
        // `.weap`-configured `missileDlight` when the missile emitted no trail desire carrying it.
        if ent.e_type == ET_MISSILE
            && !has_emitted_light
            && (weap_file.is_some() || ent.state.pos.tr_type != TrajectoryType::Stationary)
            && let Some((kind, color, intensity, range)) =
                missile_dlight_spec(ent.weapon, weap_file)
        {
            state.seen_standalone_lights.insert(ent.number);
            let next_light = state.standalone_lights.entry(ent.number).or_insert(now);
            if now >= *next_light {
                *next_light = now + f64::from(LIGHT_REFRESH_SEC);
                lights.write(SpawnCombatLightEvent {
                    pos: et_pos_to_bevy(ent.origin),
                    color,
                    intensity,
                    range,
                    duration_sec: LIGHT_REFRESH_SEC * 1.6,
                    kind,
                });
            }
        }
        // Lingering surface fire + scorch where a flame chunk comes to rest against the world.
        if ent.e_type == ET_FLAMETHROWER_CHUNK
            && !state.lingered.contains(&ent.number)
            && let Some(clip) = clip
        {
            let step = ent.velocity * 0.05;
            let tr = clip.box_trace(
                ent.origin,
                ent.origin + step + step.normalize_or_zero() * 8.0,
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_SHOT,
            );
            if (tr.fraction < 1.0 && !tr.start_solid) || ent.velocity.length_squared() < 400.0 {
                state.lingered.insert(ent.number);
                let normal = if tr.fraction < 1.0 {
                    tr.plane_normal
                } else {
                    glam::Vec3::Z
                };
                if lingering_count < MAX_LINGERING_FIRE {
                    lingering_count += 1;
                    spawn_lingering_fire(
                        &mut commands,
                        presets,
                        et_pos_to_bevy(tr.end_pos),
                        density,
                    );
                }
                decals.write(SpawnDecalEvent {
                    pos: et_pos_to_bevy(tr.end_pos),
                    normal: et_dir_to_bevy(normal),
                    radius: 14.0,
                    kind: DecalKind::ScorchMark,
                    rotation: None,
                });
            }
        }
    }
    state.lingered.retain(|n| state.chunk_numbers.contains(n));
    state
        .landmine_triggered_ms
        .retain(|n, _| state.seen_landmines.contains(n));
    state
        .standalone_lights
        .retain(|n, _| state.seen_standalone_lights.contains(n));

    // Retire effects whose source vanished: emission stops, puffs in flight finish.
    state.gone.extend(
        state
            .tracked
            .keys()
            .filter(|k| !state.wanted.contains_key(k))
            .copied(),
    );
    for key in state.gone.drain(..) {
        let Some(t) = state.tracked.remove(&key) else {
            continue;
        };
        if let Ok((_, spawner, _, plume)) = emitters.get_mut(t.entity) {
            if let Some(mut plume) = plume {
                // `effect1Time == -1` / despawned canister: let the cloud dissipate.
                plume.duration_sec =
                    (plume.elapsed_sec + COVERT_SMOKE_FADE_OUT_SEC).min(plume.duration_sec);
                continue;
            }
            if let Some(mut spawner) = spawner {
                spawner.active = false;
            }
            commands.entity(t.entity).try_insert(EphemeralVfx {
                remaining_sec: retirement_secs(key.1),
            });
        } else {
            commands.entity(t.entity).try_despawn();
        }
    }

    for (key, d) in state.wanted.drain() {
        let (stream_life, hit) = if d.kind == EntityFxKind::FlameStream {
            let (reach, hit) = flame_reach(clip, d.pos, d.dir);
            ((reach / FLAME_SPEED).max(0.12), hit)
        } else {
            (1.0, None)
        };
        let rotation = if d.kind == EntityFxKind::FlameStream {
            Quat::from_rotation_arc(Vec3::Z, d.dir.normalize_or(Vec3::Z))
        } else {
            Quat::IDENTITY
        };
        let tracked = state.tracked.get(&key).copied();
        match tracked.and_then(|t| emitters.get_mut(t.entity).ok().map(|q| (t, q))) {
            Some((_, (mut tf, spawner, props, plume))) => {
                let prev_pos = tf.translation;
                if tf.translation != d.pos || tf.rotation != rotation {
                    tf.translation = d.pos;
                    tf.rotation = rotation;
                }
                if let Some(mut plume) = plume {
                    plume.center = d.pos;
                    if d.radius > 0.0 {
                        plume.occlusion_radius = d.radius;
                        tf.scale =
                            Vec3::splat((d.radius / COVERT_SMOKE_DEFAULT_RADIUS).clamp(0.25, 4.0));
                    }
                    // Keep the cloud alive (and emitting) while the canister reports smoke.
                    plume.duration_sec = plume.elapsed_sec + COVERT_SMOKE_FADE_OUT_SEC + 0.5;
                }
                if let Some(mut spawner) = spawner {
                    let rate = SpawnerSettings::rate((d.rate * density).max(0.0).into());
                    if d.rate > 0.0 && spawner.settings != rate {
                        spawner.settings = rate;
                    }
                    if !spawner.active && d.rate > 0.0 {
                        spawner.active = true;
                    }
                }
                if let Some(mut props) = props {
                    if d.kind == EntityFxKind::MarkerSmoke {
                        // Spread this frame's puffs back along the path the emitter just flew.
                        let streak = pyro_streak(prev_pos, d.pos);
                        props = EffectProperties::set_if_changed(props, "streak", streak.into());
                    }
                    match d.kind {
                        EntityFxKind::FlameStream => {
                            let _ =
                                EffectProperties::set_if_changed(props, "life", stream_life.into());
                        }
                        EntityFxKind::BarrelFire
                        | EntityFxKind::FlameChunk
                        | EntityFxKind::BodyFire
                        | EntityFxKind::MarkerSmoke
                        | EntityFxKind::Smoker
                        | EntityFxKind::Smoking
                        | EntityFxKind::BodySmoke => {
                            let _ = EffectProperties::set_if_changed(props, "drift", d.dir.into());
                        }
                        _ => {}
                    }
                }
            }
            None => {
                if let Some(old) = tracked {
                    commands.entity(old.entity).try_despawn();
                }
                let entity = match d.kind {
                    EntityFxKind::CovertSmoke | EntityFxKind::BurningWreck => {
                        let (kind, radius) = if d.kind == EntityFxKind::CovertSmoke {
                            (SmokeKind::CovertSmoke, d.radius)
                        } else {
                            (SmokeKind::BurningTank, 0.0)
                        };
                        let e = spawn_smoke_plume_with(
                            &mut commands,
                            presets,
                            *quality,
                            d.pos,
                            radius,
                            COVERT_SMOKE_FADE_OUT_SEC + 0.5,
                            kind,
                            smoke_pvs_cluster(bsp, d.pos, radius, kind),
                            None,
                        );
                        commands.entity(e).insert(EntityFx {
                            entity_num: key.0,
                            kind: d.kind,
                        });
                        e
                    }
                    _ => {
                        if state.tracked.len() >= MAX_TRACKED_ENTITY_FX {
                            continue;
                        }
                        let Some(handle) = effect_for(presets, d.kind) else {
                            continue;
                        };
                        let mut ec = commands.spawn((
                            ParticleEffect::new(handle),
                            EffectSpawner::new(&SpawnerSettings::rate(
                                (d.rate * density).max(1.0).into(),
                            )),
                            desire_properties(&d, stream_life),
                            Transform::from_translation(d.pos).with_rotation(rotation),
                            EntityFx {
                                entity_num: key.0,
                                kind: d.kind,
                            },
                        ));
                        if matches!(
                            d.kind,
                            EntityFxKind::MarkerSmoke
                                | EntityFxKind::Smoker
                                | EntityFxKind::Smoking
                                | EntityFxKind::BodySmoke
                                | EntityFxKind::RocketTrail
                        ) {
                            ec.insert(EffectMaterial {
                                images: vec![presets.sprites.smoke_puff.clone()],
                            });
                        }
                        ec.id()
                    }
                };
                state.tracked.insert(
                    key,
                    Tracked {
                        entity,
                        next_light_secs: now,
                        next_linger_secs: now,
                    },
                );
            }
        }

        let Some(t) = state.tracked.get_mut(&key) else {
            continue;
        };
        // Flamethrower stream: fire clings where the jet meets the world.
        if let Some((hit_pos, hit_normal)) = hit
            && now >= t.next_linger_secs
        {
            t.next_linger_secs = now + 0.3;
            if lingering_count < MAX_LINGERING_FIRE {
                lingering_count += 1;
                spawn_lingering_fire(&mut commands, presets, et_pos_to_bevy(hit_pos), density);
            }
            decals.write(SpawnDecalEvent {
                pos: et_pos_to_bevy(hit_pos),
                normal: et_dir_to_bevy(hit_normal),
                radius: 16.0,
                kind: DecalKind::ScorchMark,
                rotation: None,
            });
        }
        if let Some((kind, color, intensity, range)) = d.light
            && now >= t.next_light_secs
        {
            t.next_light_secs = now + f64::from(LIGHT_REFRESH_SEC);
            let pos = if d.kind == EntityFxKind::FlameStream {
                d.pos + d.dir.normalize_or(Vec3::Z) * (stream_life * FLAME_SPEED * 0.5)
            } else {
                d.pos
            };
            lights.write(SpawnCombatLightEvent {
                pos,
                color,
                intensity,
                range,
                duration_sec: LIGHT_REFRESH_SEC * 1.6,
                kind,
            });
        }
    }
}

/// Maximum concurrent tracked `EntityFx` Hanabi emitters (prevents unbounded flamethrower chunk explosion).
const MAX_TRACKED_ENTITY_FX: usize = 48;
/// Maximum concurrent lingering surface-fire emitters (`spawn_lingering_fire`).
const MAX_LINGERING_FIRE: usize = 16;

/// Retirement duration for each [`EntityFxKind`] once its source entity vanishes (matches max
/// particle lifetime rather than lingering for 8 seconds).
const fn retirement_secs(kind: EntityFxKind) -> f32 {
    match kind {
        EntityFxKind::FlameChunk | EntityFxKind::BodyFire | EntityFxKind::BarrelFire => 0.65,
        EntityFxKind::FlameStream => 1.2,
        EntityFxKind::BurningWreck => 1.5,
        EntityFxKind::Bubbles => 1.2,
        EntityFxKind::RocketTrail => 1.0,
        EntityFxKind::Smoker => SMOKER_MAX_LIFE_SECS,
        // Pyro puffs live up to 7.6 s; a falling shell's trail must outlive the shell.
        EntityFxKind::MarkerSmoke => 8.0,
        EntityFxKind::Smoking | EntityFxKind::BodySmoke | EntityFxKind::CovertSmoke => 3.5,
    }
}

/// Marker on lingering surface-fire emitters spawned by [`spawn_lingering_fire`].
#[derive(Component, Debug, Clone, Copy)]
pub struct LingeringFire;

/// Short-lived fire burning on a surface (a flame chunk or the stream hitting the world).
fn spawn_lingering_fire(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    pos: Vec3,
    density: f32,
) {
    commands.spawn((
        LingeringFire,
        ParticleEffect::new(presets.fx.fire.clone()),
        EffectSpawner::new(&SpawnerSettings::rate((24.0 * density).max(4.0).into())),
        EffectProperties::default().with_properties([
            ("size".to_owned(), 16.0_f32.into()),
            ("drift".to_owned(), Vec3::ZERO.into()),
        ]),
        Transform::from_translation(pos + Vec3::Y * 4.0),
        EphemeralVfx { remaining_sec: 1.2 },
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::EntityState;

    fn entity(e_type: i32, weapon: i32, f: impl FnOnce(&mut EntityState)) -> InterpolatedEntity {
        let mut state = EntityState {
            e_type,
            weapon,
            ..Default::default()
        };
        f(&mut state);
        InterpolatedEntity {
            number: 77,
            e_type,
            e_flags: state.e_flags,
            origin: glam::Vec3::new(100.0, 200.0, 50.0),
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::new(0.0, 0.0, 0.0),
            inline_model_index: None,
            model_index: 0,
            weapon,
            client_num: 0,
            team_num: state.team_num,
            teleported: false,
            state,
        }
    }

    fn kinds(d: &[FxDesire]) -> Vec<EntityFxKind> {
        d.iter().map(|d| d.kind).collect()
    }

    fn desires_for(ent: &InterpolatedEntity, cg_time: i32) -> Vec<FxDesire> {
        let mut out = Vec::new();
        entity_fx_desires(ent, cg_time, None, &mut out);
        out
    }

    #[test]
    fn smoke_bomb_grows_a_tactical_cloud_from_effect1time() {
        let idle = entity(ET_MISSILE, WP_SMOKE_BOMB, |s| s.effect1_time = 0);
        assert!(desires_for(&idle, 0).is_empty());
        let live = entity(ET_MISSILE, WP_SMOKE_BOMB, |s| s.effect1_time = 400);
        let d = desires_for(&live, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::CovertSmoke]);
        assert!((d[0].radius - 300.0).abs() < 1e-3);
        assert!(d[0].pos.y > et_pos_to_bevy(live.origin).y + 31.0);
    }

    #[test]
    fn smoke_marker_is_team_tinted() {
        let axis = entity(ET_MISSILE, WP_SMOKE_MARKER, |s| s.team_num = 1);
        let allies = entity(ET_MISSILE, WP_SMOKE_MARKER, |s| s.team_num = TEAM_ALLIES);
        let a = desires_for(&axis, 0);
        let b = desires_for(&allies, 0);
        assert_eq!(kinds(&a), vec![EntityFxKind::MarkerSmoke]);
        let (ra, rb) = (a[0].tint.to_srgba(), b[0].tint.to_srgba());
        assert!(ra.red > ra.blue, "axis marker smoke is red");
        assert!(rb.blue > rb.red, "allied marker smoke is blue");
    }

    #[test]
    fn flying_rockets_trail_smoke_and_light_but_resting_ones_do_not() {
        let flying = entity(ET_MISSILE, WP_PANZERFAUST, |s| {
            s.pos.tr_type = TrajectoryType::Linear;
        });
        let d = desires_for(&flying, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::RocketTrail]);
        assert!(matches!(d[0].light, Some((CombatLightKind::Rocket, ..))));
        let resting = entity(ET_MISSILE, WP_PANZERFAUST, |_| {});
        assert!(desires_for(&resting, 0).is_empty());
        let barrel = entity(ET_FLAMEBARREL, 0, |s| {
            s.pos.tr_type = TrajectoryType::Gravity
        });
        assert_eq!(
            kinds(&desires_for(&barrel, 0)),
            vec![EntityFxKind::RocketTrail, EntityFxKind::BarrelFire]
        );
    }

    #[test]
    fn burning_players_flamethrowers_chunks_and_smokers_emit() {
        let burning = entity(ET_PLAYER, 0, |s| {
            s.on_fire_start = 900;
            s.on_fire_end = 2000;
        });
        assert!(kinds(&desires_for(&burning, 1000)).contains(&EntityFxKind::BodyFire));
        assert!(!kinds(&desires_for(&burning, 2500)).contains(&EntityFxKind::BodyFire));

        let firing = entity(ET_PLAYER, WP_FLAMETHROWER, |s| s.e_flags = EF_FIRING);
        let d = desires_for(&firing, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::FlameStream]);
        assert!(d[0].dir.length() > 0.9, "jet follows the view direction");

        let mut chunk = entity(ET_FLAMETHROWER_CHUNK, 0, |_| {});
        chunk.number = 75;
        let d = desires_for(&chunk, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::FlameChunk]);
        assert!(matches!(
            d[0].light,
            Some((CombatLightKind::Flamethrower, ..))
        ));

        let smoker = entity(ET_SMOKER, 0, |s| {
            s.time = 4000;
            s.constant_light = 100;
            s.density = 3;
        });
        let d = desires_for(&smoker, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::Smoker]);
        assert!((d[0].rate - 10.0).abs() < 1e-3);
        assert!((d[0].life - 4.0).abs() < 1e-3);

        // `SP_target_smoke` defaults (glider's crash smoke, `spawnflags 5`): black puffs, 5 s
        // life fading from 2 s, 24 -> 96 half-size, rising 50 u/s with +-24 u/s sideways jitter.
        let black = entity(ET_SMOKER, 0, |s| {
            s.time = 5000;
            s.time2 = 2000;
            s.angles2 = glam::Vec3::new(24.0, 96.0, 50.0);
            s.constant_light = 100;
            s.origin2 = glam::Vec3::Z;
        });
        let d = &desires_for(&black, 0)[0];
        assert!((d.life - 5.0).abs() < 1e-3);
        assert!((d.fade - 0.4).abs() < 1e-3);
        assert_eq!((d.size, d.size_end), (48.0, 192.0));
        assert!((d.dir - Vec3::new(0.0, 50.0, 0.0)).length() < 1e-3);
        assert_eq!(d.spread, Vec3::new(24.0, 0.0, 24.0));
        assert_eq!(d.tint, Color::BLACK);

        // `spawnflags 2` white smoke with reversed gravity (`spawnflags 8` -> `frame 1`).
        let white = entity(ET_SMOKER, 0, |s| {
            s.density = 4;
            s.frame = 1;
            s.time = 5000;
            s.angles2 = glam::Vec3::new(24.0, 96.0, 50.0);
            s.constant_light = 100;
        });
        let d = &desires_for(&white, 0)[0];
        assert!(d.dir.y < -49.0, "frame 1 sinks");
        assert_ne!(d.tint, Color::BLACK);

        let wreck = entity(0, 0, |s| s.e_flags = EF_SMOKINGBLACK);
        assert_eq!(
            kinds(&desires_for(&wreck, 0)),
            vec![EntityFxKind::BurningWreck]
        );
    }

    fn water_clip() -> ClipMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
            BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let mins = glam::Vec3::new(-4096.0, -4096.0, -4096.0);
        let maxs = glam::Vec3::new(4096.0, 4096.0, 4096.0);
        let mut planes = vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        for (normal, dist) in [
            (glam::Vec3::X, maxs.x),
            (-glam::Vec3::X, -mins.x),
            (glam::Vec3::Y, maxs.y),
            (-glam::Vec3::Y, -mins.y),
            (glam::Vec3::Z, maxs.z),
            (-glam::Vec3::Z, -mins.z),
        ] {
            brush_sides.push(BspBrushSide {
                plane_num: planes.len() as i32,
                shader_num: 0,
            });
            planes.push(BspPlane { normal, dist });
        }
        let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        };
        let bsp = etgold_bsp::BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/liquids/water".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_WATER as i32,
            }],
            planes,
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096; 3],
                maxs: [4096; 3],
            }],
            leaves: vec![
                leaf(0, [0, -4096, -4096], [4096; 3]),
                leaf(1, [-4096; 3], [0, 4096, 4096]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: vec![0],
            models: vec![BspModel {
                mins,
                maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 1,
            }],
            brushes: vec![BspBrush {
                first_side: 0,
                num_sides: 6,
                shader_num: 0,
            }],
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };
        ClipMap::from_bsp(&bsp)
    }

    #[test]
    fn weap_missile_dlight_drives_projectile_lights() {
        let custom = WeaponFile {
            missile_trail_func: Some("GrenadeTrail".to_owned()),
            missile_dlight: Some(160.0),
            missile_dlight_color: Some([0.2, 0.8, 1.0]),
            ..WeaponFile::default()
        };

        let grenade = entity(ET_MISSILE, WP_GRENADE_LAUNCHER, |s| {
            s.pos.tr_type = TrajectoryType::Gravity;
        });
        let mut out = Vec::new();
        entity_fx_desires_with_weap(&grenade, 0, None, Some(&custom), None, &mut out);
        assert_eq!(kinds(&out), vec![EntityFxKind::Smoking]);
        let Some((kind, color, _, range)) = out[0].light else {
            panic!("expected .weap missileDlight on grenade");
        };
        assert_eq!(kind, CombatLightKind::Rocket);
        assert!((range - 160.0).abs() < 1e-4);
        let rgba = color.to_srgba();
        assert!((rgba.red - 0.2).abs() < 1e-4);
        assert!((rgba.green - 0.8).abs() < 1e-4);
        assert!((rgba.blue - 1.0).abs() < 1e-4);

        // `.weap` with zero `missileDlight` suppresses rocket light even on panzerfaust.
        let unlit = WeaponFile {
            missile_trail_func: Some("RocketTrail".to_owned()),
            missile_dlight: Some(0.0),
            missile_dlight_color: Some([1.0, 0.5, 0.1]),
            ..WeaponFile::default()
        };
        assert!(missile_dlight_spec(WP_PANZERFAUST, Some(&unlit)).is_none());

        // `.weap` with radius but missing/zero color produces no light (`smokemarker.weap`).
        let mut zero_color = WeaponFile {
            missile_dlight: Some(200.0),
            ..WeaponFile::default()
        };
        assert!(missile_dlight_spec(WP_SMOKE_MARKER, Some(&zero_color)).is_none());
        zero_color.missile_dlight_color = Some([0.0, 0.0, 0.0]);
        assert!(missile_dlight_spec(WP_SMOKE_MARKER, Some(&zero_color)).is_none());
    }

    #[test]
    fn triggered_landmine_emits_one_second_team_colored_warning_smoke() {
        let armed = entity(ET_MISSILE, WP_LANDMINE, |s| {
            s.effect1_time = 1;
            s.team_num = TEAM_ALLIES;
        });
        let mut out = Vec::new();
        entity_fx_desires_with_weap(&armed, 5000, None, None, None, &mut out);
        assert!(
            out.is_empty(),
            "armed-but-untriggered landmine emits no smoke"
        );

        let triggered_allied = entity(ET_MISSILE, WP_LANDMINE, |s| {
            s.effect1_time = 2;
            s.team_num = TEAM_ALLIES;
        });
        let triggered_axis = entity(ET_MISSILE, WP_LANDMINE, |s| {
            s.effect1_time = 2;
            s.team_num = 1;
        });

        // Within the 1000 ms burst window: emits team-colored MarkerSmoke.
        out.clear();
        entity_fx_desires_with_weap(&triggered_allied, 5500, None, None, Some(5000), &mut out);
        assert_eq!(kinds(&out), vec![EntityFxKind::MarkerSmoke]);
        let allied_c = out[0].tint.to_srgba();
        assert!(allied_c.blue > allied_c.red, "allied mine smoke is blue");

        out.clear();
        entity_fx_desires_with_weap(&triggered_axis, 6000, None, None, Some(5000), &mut out);
        assert_eq!(kinds(&out), vec![EntityFxKind::MarkerSmoke]);
        let axis_c = out[0].tint.to_srgba();
        assert!(axis_c.red > axis_c.blue, "axis mine smoke is red");

        // After 1000 ms: warning smoke burst stops.
        out.clear();
        entity_fx_desires_with_weap(&triggered_allied, 6001, None, None, Some(5000), &mut out);
        assert!(out.is_empty(), "landmine warning smoke stops after 1 s");
    }

    #[test]
    fn grenades_and_riflenades_emit_flight_smoke_underwater_bubbles_and_weap_trail() {
        let water = water_clip();
        for weapon in [WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_GPG40, WP_M7] {
            let moving = entity(ET_MISSILE, weapon, |s| {
                s.pos.tr_type = TrajectoryType::Gravity;
            });
            // In air: light flight smoke trail (`CG_GrenadeTrail`).
            let air = desires_for(&moving, 0);
            assert_eq!(
                kinds(&air),
                vec![EntityFxKind::Smoking],
                "weapon {weapon} should emit airborne grenade trail"
            );

            // Underwater: bubble trail (`EntityFxKind::Bubbles`).
            let mut sub = Vec::new();
            entity_fx_desires_with_weap(&moving, 0, Some(&water), None, None, &mut sub);
            assert_eq!(
                kinds(&sub),
                vec![EntityFxKind::Bubbles],
                "weapon {weapon} should emit underwater bubbles"
            );

            // Stationary on ground: no trail.
            let resting = entity(ET_MISSILE, weapon, |_| {});
            assert!(desires_for(&resting, 0).is_empty());
        }

        // `.weap` `missileTrailFunc` override drives the trail kind.
        let rocket_weap = WeaponFile {
            missile_trail_func: Some("RocketTrail".to_owned()),
            ..WeaponFile::default()
        };
        let gpg40 = entity(ET_MISSILE, WP_GPG40, |s| {
            s.pos.tr_type = TrajectoryType::Gravity;
        });
        let mut out = Vec::new();
        entity_fx_desires_with_weap(&gpg40, 0, None, Some(&rocket_weap), None, &mut out);
        assert_eq!(kinds(&out), vec![EntityFxKind::RocketTrail]);
    }

    #[test]
    fn flamethrower_stream_gating_pilot_light_and_local_player_burning() {
        // #401: underwater, prone-crawling, mounted, and zooming players emit neither flame jet
        // nor firelight; loaded non-firing flamethrower emits an idle pilot flame; a burning
        // local player populates `on_fire_start`/`on_fire_end` for 3P BodyFire/BodySmoke.
        let water = water_clip();

        // Underwater firing -> suppressed (no FlameStream, no firelight, no pilot).
        let firing = entity(ET_PLAYER, WP_FLAMETHROWER, |s| s.e_flags = EF_FIRING);
        let mut out = Vec::new();
        entity_fx_desires_full(
            &firing,
            1000,
            Some(&water),
            None,
            None,
            Some(true),
            &mut out,
        );
        assert!(
            out.is_empty(),
            "underwater flamethrower must emit no flame jet or light: {out:?}"
        );

        // Prone-crawling, mounted, or zooming while firing -> suppressed.
        for blocker in [
            EF_PRONE_MOVING,
            EF_ZOOMING,
            EF_MG42_ACTIVE,
            EF_AAGUN_ACTIVE,
            EF_MOUNTEDTANK,
            EF_DEAD,
        ] {
            let blocked = entity(ET_PLAYER, WP_FLAMETHROWER, |s| {
                s.e_flags = EF_FIRING | blocker;
            });
            out.clear();
            entity_fx_desires_full(&blocked, 1000, None, None, None, Some(true), &mut out);
            assert!(
                out.is_empty(),
                "flamethrower blocked by flag {blocker:#x} must emit nothing: {out:?}"
            );
        }

        // Idle loaded flamethrower in air emits pilot light (no 320-unit firelight).
        let idle = entity(ET_PLAYER, WP_FLAMETHROWER, |_| {});
        out.clear();
        entity_fx_desires_full(&idle, 1000, None, None, None, Some(true), &mut out);
        assert_eq!(kinds(&out), vec![EntityFxKind::FlameChunk]);
        assert!(out[0].light.is_none());
        assert!(out[0].size < 10.0, "pilot flame stays small");

        // Idle unloaded local flamethrower emits no pilot light; underwater idle also suppressed.
        out.clear();
        entity_fx_desires_full(&idle, 1000, None, None, None, Some(false), &mut out);
        assert!(out.is_empty());
        entity_fx_desires_full(&idle, 1000, Some(&water), None, None, Some(true), &mut out);
        assert!(out.is_empty());

        // Burning local player (`ps.on_fire_start`) populates `on_fire_start`/`on_fire_end` so
        // third-person view renders `BodyFire` + `BodySmoke` for 2000 ms (unless invulnerable).
        let mut ps = etgold_net::PlayerState {
            client_num: 2,
            on_fire_start: 1000,
            ..Default::default()
        };
        let local_burning = local_player_entity_from_ps(&ps, 1500);
        assert_eq!(local_burning.state.on_fire_start, 1000);
        assert_eq!(local_burning.state.on_fire_end, 3000);
        out.clear();
        entity_fx_desires(&local_burning, 1500, None, &mut out);
        assert_eq!(
            kinds(&out),
            vec![EntityFxKind::BodyFire, EntityFxKind::BodySmoke]
        );
        // After 2000 ms burn window ends.
        out.clear();
        entity_fx_desires(&local_burning, 3001, None, &mut out);
        assert!(out.is_empty());
        // Spawn-shielded (`PW_INVULNERABLE`) local player does not burn.
        ps.powerups[PW_INVULNERABLE] = 5000;
        let local_invuln = local_player_entity_from_ps(&ps, 1500);
        out.clear();
        entity_fx_desires(&local_invuln, 1500, None, &mut out);
        assert!(out.is_empty());
    }
}
