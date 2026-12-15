//! The `CG_AddCEntity` effect dispatch: which continuous effects ([`FxDesire`]) an
//! interpolated entity wants this frame. Pure functions of the entity state, the collision map
//! and its `.weap` file.

use bevy::prelude::*;
use etgold_cgame::bg_public::{
    EF_AAGUN_ACTIVE, EF_CROUCHING, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_PRONE, EF_ZOOMING, ET_CORPSE,
    ET_FLAMEBARREL, ET_MISSILE, ET_PLAYER, ET_RAMJET, ET_SMOKER, PW_INVULNERABLE,
};
use etgold_cgame::{InterpolatedEntity, WeaponId};
use etgold_models::WeaponFile;
use etgold_net::TrajectoryType;
use etgold_physics::ClipMap;
use etgold_physics::contents::{CONTENTS_SOLID, CONTENTS_WATER, MASK_WATER};

use crate::bridge::world::{ET_FIRE_COLUMN_SMOKE, ET_FLAMETHROWER_CHUNK};
use crate::render::characters::{EF_DEAD, EF_FIRING};
use crate::render::coords::et_to_bevy_pos;
use crate::render::weapons::{EF_PRONE_MOVING, WP_FLAMETHROWER};
use crate::vfx::lights::CombatLightKind;
use crate::vfx::pyro_smoke::pyro_rate_for_speed;
use crate::vfx::smoke::{SMOKEBOMB_FINAL_RADIUS, SMOKEBOMB_OCCLUSION_RATIO};

pub(super) const EF_SMOKINGBLACK: i32 = 0x0000_0800;
const EF_SMOKING: i32 = 0x0000_2000;

/// Flamethrower / burning dlight (`cg_flamethrower.c`: radius 320, `1.0 0.603922 0.207843`).
const FLAME_LIGHT_RANGE: f32 = 320.0;
/// Idle blue pilot light dlight (`cg_flamethrower.c:1116`: radius 80, `0.2 0.21 0.5`).
const PILOT_LIGHT_RANGE: f32 = 80.0;
/// Idle pilot flame jet speed along emitter `+Z` (`FLAME_PILOT` local-space cone, ~4–5 u long).
const PILOT_IDLE_SPEED: f32 = 55.0;
/// Firing blue ignition core speed along emitter `+Z` (`cg_flamethrower.c`: `nozzleFlame`).
const PILOT_FIRE_SPEED: f32 = 260.0;

/// Flags that prevent any held flamethrower rendering (`CG_AddPlayerWeapon` early returns, #401).
const EF_FLAMETHROWER_HIDDEN: i32 =
    EF_DEAD | EF_ZOOMING | EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK;

/// Duration (ms) of a local player's burning visual (`cg_players.c:62`: `onFireStart + 2000`).
const LOCAL_ON_FIRE_DURATION_MS: i32 = 2000;

// Internal (ET:Legacy) `weapon_t` numbers.
pub(super) const WP_GRENADE_LAUNCHER: i32 = WeaponId::GrenadeLauncher.as_i32();
pub(super) const WP_PANZERFAUST: i32 = WeaponId::Panzerfaust.as_i32();
pub(super) const WP_GRENADE_PINEAPPLE: i32 = WeaponId::GrenadePineapple.as_i32();
const WP_ARTY: i32 = WeaponId::Artillery.as_i32();
const WP_DYNAMITE: i32 = WeaponId::Dynamite.as_i32();
const WP_MAPMORTAR: i32 = WeaponId::MapMortar.as_i32();
pub(super) const WP_SMOKE_MARKER: i32 = WeaponId::SmokeMarker.as_i32();
pub(super) const WP_LANDMINE: i32 = WeaponId::Landmine.as_i32();
pub(super) const WP_SMOKE_BOMB: i32 = WeaponId::SmokeGrenade.as_i32();
const WP_MORTAR: i32 = WeaponId::Mortar.as_i32();
pub(super) const WP_GPG40: i32 = WeaponId::Gpg40.as_i32();
pub(super) const WP_M7: i32 = WeaponId::M7.as_i32();
const WP_MORTAR_SET: i32 = WeaponId::MortarSet.as_i32();
const WP_MORTAR2: i32 = WeaponId::Mortar2.as_i32();
const WP_MORTAR2_SET: i32 = WeaponId::Mortar2Set.as_i32();
const WP_BAZOOKA: i32 = WeaponId::Bazooka.as_i32();

/// `TEAM_ALLIES`.
pub(super) const TEAM_ALLIES: i32 = 2;

/// Triggered `WP_LANDMINE` (`effect1Time == 2`) warning smoke burst duration (ms,
/// `cg_weapons.c:478`).
const LANDMINE_WARNING_SMOKE_MS: i32 = 1000;

/// `SMOKEBOMB_STARTRADIUS`: the canister only smokes once its radius grows past this.
const SMOKEBOMB_START_RADIUS: i32 = 16;

/// Kind of continuous effect attached to an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityFxKind {
    CovertSmoke,
    MarkerSmoke,
    RocketTrail,
    BarrelFire,
    AreaFire,
    Bubbles,
    Smoker,
    Smoking,
    BarrelSmoke,
    BurningWreck,
    FlameChunk,
    FlamePilot,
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
    /// Jet speed along emitter `+Z` ([`EntityFxKind::FlamePilot`]).
    pub speed: f32,
    pub tint: Color,
    pub size: f32,
    /// End-of-life diameter ([`EntityFxKind::Smoker`]; `size` is the spawn diameter).
    pub size_end: f32,
    /// Bevy-space velocity jitter, or horizontal spawn half-extents for area fire.
    pub spread: Vec3,
    pub life: f32,
    /// Lifetime fraction after which the particle fades out ([`EntityFxKind::Smoker`]).
    pub fade: f32,
    /// Horizontal spawn box for rising soot, independent of its velocity jitter.
    pub pool_half_extents: Option<Vec3>,
    /// Tactical smoke occlusion radius ([`EntityFxKind::CovertSmoke`]).
    pub radius: f32,
    pub light: Option<(CombatLightKind, Color, f32, f32)>,
}

impl FxDesire {
    pub(super) fn new(kind: EntityFxKind, pos: Vec3) -> Self {
        Self {
            kind,
            pos,
            dir: Vec3::ZERO,
            rate: 0.0,
            speed: 0.0,
            tint: Color::WHITE,
            size: 16.0,
            size_end: 16.0,
            spread: Vec3::ZERO,
            life: 1.0,
            fade: 0.0,
            pool_half_extents: None,
            radius: 0.0,
            light: None,
        }
    }
}

/// Longest `target_smoke` puff life honoured (seconds); also how long a retired smoker lingers.
pub(super) const SMOKER_MAX_LIFE_SECS: f32 = 20.0;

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
    d.dir = et_to_bevy_pos(finite(vel));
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

fn pilot_light() -> (CombatLightKind, Color, f32, f32) {
    (
        CombatLightKind::Flamethrower,
        Color::srgb(0.2, 0.25, 0.65),
        6_000.0,
        PILOT_LIGHT_RANGE,
    )
}

pub(super) fn point_contents(clip: Option<&ClipMap>, p: glam::Vec3) -> u32 {
    clip.map_or(0, |c| c.point_contents(p, 0))
}

/// Supported `.weap` `missileTrailFunc` values (`CG_RW_ParseClient`): `GrenadeTrail`,
/// `RocketTrail`, `PyroSmokeTrail` and `DynamiteTrail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MissileTrail {
    /// `CG_GrenadeTrail`: light flight smoke in air, bubbles in water.
    Grenade,
    /// `CG_RocketTrail`: heavy rocket exhaust in air, bubbles in water.
    Rocket,
    /// `CG_PyroSmokeTrail`: team-colored marker smoke (or 1 s warning smoke on triggered
    /// `WP_LANDMINE`).
    PyroSmoke,
    /// `CG_DynamiteTrail`: forced fuse dynamic light (driven by `bridge::world`).
    Dynamite,
}

impl MissileTrail {
    /// Parses a `.weap` `missileTrailFunc` string (case-insensitive, matching `Q_stricmp`).
    #[must_use]
    pub fn parse(name: Option<&str>) -> Option<Self> {
        let name = name?.trim();
        if name.eq_ignore_ascii_case("GrenadeTrail") {
            Some(Self::Grenade)
        } else if name.eq_ignore_ascii_case("RocketTrail") {
            Some(Self::Rocket)
        } else if name.eq_ignore_ascii_case("PyroSmokeTrail") {
            Some(Self::PyroSmoke)
        } else if name.eq_ignore_ascii_case("DynamiteTrail") {
            Some(Self::Dynamite)
        } else {
            None
        }
    }

    /// Stock `missileTrailFunc` default when no `.weap` file is available.
    #[must_use]
    pub const fn stock_default(weapon: i32) -> Option<Self> {
        match weapon {
            WP_PANZERFAUST | WP_BAZOOKA => Some(Self::Rocket),
            WP_GRENADE_LAUNCHER | WP_GRENADE_PINEAPPLE | WP_MAPMORTAR | WP_SMOKE_BOMB
            | WP_MORTAR | WP_GPG40 | WP_M7 | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET => {
                Some(Self::Grenade)
            }
            WP_ARTY | WP_SMOKE_MARKER | WP_LANDMINE => Some(Self::PyroSmoke),
            WP_DYNAMITE => Some(Self::Dynamite),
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
/// into `out`, honoring `.weap` `missileTrailFunc` / `missileDlight` / `missileDlightColor`
/// (stock defaults without `weap`), triggered `WP_LANDMINE` smoke timing, and optional
/// `flame_loaded` ammo knowledge for the local player's flamethrower pilot light
/// (`cg_weapons.c:2651`, #401).
pub fn entity_fx_desires(
    ent: &InterpolatedEntity,
    cg_time: i32,
    clip: Option<&ClipMap>,
    weap: Option<&WeaponFile>,
    landmine_trigger_ms: Option<i32>,
    flame_loaded: Option<bool>,
    out: &mut Vec<FxDesire>,
) {
    let s = &ent.state;
    let pos = et_to_bevy_pos(ent.origin);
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
                // `CG_RenderSmokeGrenadeSmoke` (`cg_effects.c`): trace `+32 u` above the canister
                // against `CONTENTS_SOLID` and suppress emission when embedded in solid geometry.
                let emit_pos = if let Some(clip) = clip {
                    let top_et = ent.origin + glam::Vec3::Z * 32.0;
                    let tr = clip.box_trace(
                        ent.origin,
                        top_et,
                        glam::Vec3::ZERO,
                        glam::Vec3::ZERO,
                        0,
                        CONTENTS_SOLID,
                    );
                    if tr.start_solid {
                        None
                    } else {
                        Some(et_to_bevy_pos(tr.end_pos))
                    }
                } else {
                    Some(pos + Vec3::Y * 32.0)
                };
                if let Some(emit_pos) = emit_pos {
                    let mut d = FxDesire::new(EntityFxKind::CovertSmoke, emit_pos);
                    d.radius = (s.effect1_time as f32 * SMOKEBOMB_OCCLUSION_RATIO)
                        .min(SMOKEBOMB_FINAL_RADIUS * SMOKEBOMB_OCCLUSION_RATIO);
                    d.light = missile_light.take();
                    out.push(d);
                }
            } else {
                let trail = if ent.e_type != ET_MISSILE {
                    Some(MissileTrail::Rocket)
                } else {
                    MissileTrail::resolve(weapon, weap)
                };
                match trail {
                    Some(MissileTrail::PyroSmoke) => {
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
                            // Resting canisters emit airy rising wisps rather than dense opaque
                            // walls; moving spotter/arty trails stay continuous in flight (#212).
                            let rate_scale = if moving { 0.72 } else { 0.52 };
                            d.rate = pyro_rate_for_speed(speed) * rate_scale;
                            d.size = if is_landmine {
                                0.52
                            } else if moving {
                                0.48
                            } else {
                                0.78
                            };
                            d.life = 1.0;
                            d.dir = if is_landmine {
                                Vec3::new(12.5, 29.0, 4.2)
                            } else {
                                Vec3::new(14.0, 38.0, 5.0)
                            };
                            d.tint = if s.team_num == TEAM_ALLIES {
                                Color::srgba(0.5, 0.5, 1.0, 0.42)
                            } else {
                                Color::srgba(1.0, 0.5, 0.5, 0.42)
                            };
                            d.light = missile_light.take();
                            out.push(d);
                        }
                    }
                    Some(MissileTrail::Rocket) => {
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
                                    140.0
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
                    Some(MissileTrail::Grenade) => {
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
                    Some(MissileTrail::Dynamite) | None => {}
                }
            }
        }
        ET_FIRE_COLUMN_SMOKE if s.effect1_time == etgold_net::protocol::NATIVE_FIRE_AREA => {
            let size = s.origin2;
            if !pos.is_finite() || !size.is_finite() || size.min_element() <= 0.0 {
                return;
            }
            // One emitter covers the entire damaging footprint. Bound the cost independently
            // of the dimensions supplied by a community map or server.
            let width = size.x.min(2048.);
            let depth = size.y.min(2048.);
            let half_extents = Vec3::new(width, 0., depth) * 0.5;
            let mut fire = FxDesire::new(EntityFxKind::AreaFire, pos + Vec3::Y * 8.);
            fire.spread = half_extents;
            fire.size = width.min(depth).clamp(36., 120.);
            fire.rate = (width * depth / 1300.).clamp(28., 440.);
            fire.light = Some(flame_light());
            out.push(fire);

            // Start translucent soot among the flame tips. Larger pools need more
            // puffs to merge overhead, but still share a single bounded emitter.
            let mut smoke = FxDesire::new(EntityFxKind::Smoker, pos + Vec3::Y * 84.);
            smoke.pool_half_extents = Some(half_extents);
            smoke.rate = (width * depth / 26_000.).clamp(10., 24.);
            smoke.size = width.min(depth).clamp(44., 120.);
            smoke.size_end = smoke.size * 4.;
            smoke.dir = Vec3::new(38., 165., 6.);
            smoke.spread = Vec3::new(56., 22., 56.);
            smoke.tint = Color::srgba(0.16, 0.135, 0.12, 0.54);
            smoke.life = 5.5;
            smoke.fade = 0.4;
            out.push(smoke);
        }
        ET_SMOKER | ET_FIRE_COLUMN_SMOKE => out.push(smoker_desire(s, pos)),
        ET_FLAMETHROWER_CHUNK => {
            let mut d = FxDesire::new(EntityFxKind::FlameChunk, pos);
            d.rate = 30.0;
            d.size = 18.0;
            d.dir = et_to_bevy_pos(ent.velocity) * 0.2;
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
            let (pitch, yaw) = (ent.angles.x.to_radians(), ent.angles.y.to_radians());
            let aim_dir = et_to_bevy_pos(glam::Vec3::new(
                pitch.cos() * yaw.cos(),
                pitch.cos() * yaw.sin(),
                -pitch.sin(),
            ));
            let nozzle_pos = pos + Vec3::Y * nozzle_z;
            if ent.e_flags & EF_FIRING != 0 {
                let mut d = FxDesire::new(EntityFxKind::FlameStream, nozzle_pos);
                d.dir = aim_dir;
                d.rate = 75.0;
                d.light = Some(flame_light());
                out.push(d);
                // `cg_flamethrower.c:961-986`: blue ignition nozzle jet stays active at the
                // barrel tip while firing, feeding into the roaring orange stream.
                let mut nozzle = FxDesire::new(EntityFxKind::FlamePilot, nozzle_pos);
                nozzle.dir = aim_dir;
                nozzle.rate = 110.0;
                nozzle.size = 2.7;
                nozzle.speed = PILOT_FIRE_SPEED;
                out.push(nozzle);
            } else if flame_loaded.unwrap_or(true) {
                // `CG_FireFlameChunks(..., qfalse)`: tight blue gas pilot flame + subtle 80 u
                // blue dlight at the nozzle (`cg_flamethrower.c:968, 1116`).
                let mut pilot = FxDesire::new(EntityFxKind::FlamePilot, nozzle_pos);
                pilot.dir = aim_dir;
                pilot.rate = 95.0;
                pilot.size = 2.7;
                pilot.speed = PILOT_IDLE_SPEED;
                pilot.light = Some(pilot_light());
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
