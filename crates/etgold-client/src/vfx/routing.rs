//! Converts cgame VFX / decal output (`CGameOutput::vfx` / `::decals`, native Z-up) into the
//! client's Bevy-space [`SpawnVfxEvent`] / [`SpawnDecalEvent`] / [`WaterSplashEvent`] messages,
//! doing the client-side half of ET:Legacy `CG_Bullet` / `CG_MissileHitWall`:
//!
//! - impacts are re-traced against the BSP so marks and sparks sit flush on the struck plane
//!   and take its `surfaceFlags` material (`CG_GetSoundSurfaceIndex`), honouring
//!   `SURF_NOMARKS` / `SURF_NOIMPACT` / `SURF_SKY`;
//! - bullet paths crossing `CONTENTS_WATER` splash on the water surface and leave bubble trails
//!   instead of marking the submerged wall;
//! - tracers start at the shooter's `tag_flash` (`CG_SpawnTracer`) and are skipped when the cgame
//!   hands an unset (`0,0,0`) end point;
//! - the cgame's blast multiplier (`scale`) becomes a world radius and [`ExplosionKind`], and
//!   non-fire tints (`EV_RUBBLE`, debris) become material debris instead of fireballs;
//! - non-tactical smoke (`EV_SMOKE`, overheat steam, dust) becomes tinted, non-occluding puffs;
//! - brass ejects sideways from the shooter's weapon, footprints and blood land on the ground.

use bevy::prelude::*;
use etgold_cgame::{CGameOutput, DecalKind as CgDecalKind, InterpolatedEntity, VfxKind};
use etgold_physics::ClipMap;
use etgold_physics::contents::{
    CONTENTS_WATER, MASK_SHOT, MASK_WATER, SURF_CARPET, SURF_GLASS, SURF_GRASS, SURF_GRAVEL,
    SURF_METAL, SURF_NOIMPACT, SURF_NOMARKS, SURF_SKY, SURF_SNOW, SURF_WOOD,
};

use crate::render::splash::WaterSplashEvent;
use crate::render::weapons::MuzzleAnchors;
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::gore::GoreSettings;
use crate::vfx::particles::{ExplosionKind, ImpactSurface, SpawnVfxEvent};
use crate::vfx::{et_dir_to_bevy, et_pos_to_bevy};

/// `CG_SpawnTracer`: the `tag_flash` replaces the computed muzzle when within this distance.
const TRACER_TAG_SNAP: f32 = 64.0;

/// Radius of the standard (`scale_factor == 1`) blast passed to [`SpawnVfxEvent::Explosion`].
const BASE_BLAST_RADIUS: f32 = 128.0;

/// Barrel smoke lifetime after an overheat.
const OVERHEAT_SMOKE_SECS: f32 = 3.0;

/// World size of a `scale == 1` non-tactical smoke puff.
const BASE_PUFF_RADIUS: f32 = 32.0;

/// The local client as seen by the routing (predicted playerstate).
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalShooter {
    pub client_num: i32,
    pub weapon: i32,
    /// Z-up origin.
    pub origin: glam::Vec3,
    /// View yaw (degrees).
    pub yaw: f32,
}

/// Everything [`route_cgame_vfx`] reads besides the cgame output.
pub struct VfxRouteCtx<'a> {
    pub clip: Option<&'a ClipMap>,
    pub gore: GoreSettings,
    pub anchors: Option<&'a MuzzleAnchors>,
    pub entities: &'a [InterpolatedEntity],
    pub local: LocalShooter,
}

/// Messages produced by [`route_cgame_vfx`].
#[derive(Debug, Default)]
pub struct RoutedVfx {
    pub vfx: Vec<SpawnVfxEvent>,
    pub decals: Vec<SpawnDecalEvent>,
    pub splashes: Vec<WaterSplashEvent>,
}

/// A re-traced impact on world geometry (Z-up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceHit {
    pub pos: glam::Vec3,
    pub normal: glam::Vec3,
    pub surface_flags: u32,
}

/// Impact material from BSP `surfaceFlags`, in `soundSurfaceTable` priority order
/// (`CG_GetSoundSurfaceIndex`: metal, wood, grass, gravel, glass, snow, roof, carpet; roof and
/// unflagged / rubble surfaces use the default stone effect).
#[must_use]
pub fn impact_surface_from_flags(surface_flags: u32) -> ImpactSurface {
    if surface_flags & SURF_METAL != 0 {
        ImpactSurface::Metal
    } else if surface_flags & SURF_WOOD != 0 {
        ImpactSurface::Wood
    } else if surface_flags & (SURF_GRASS | SURF_GRAVEL) != 0 {
        ImpactSurface::Dirt
    } else if surface_flags & SURF_GLASS != 0 {
        ImpactSurface::Glass
    } else if surface_flags & SURF_SNOW != 0 {
        ImpactSurface::Snow
    } else if surface_flags & SURF_CARPET != 0 {
        ImpactSurface::Carpet
    } else {
        ImpactSurface::Stone
    }
}

/// Whether the `cg_gibs` / `cg_showblood` / `cg_bloodPuff` / `cg_tracers` / `cg_tracerChance` /
/// `cg_brassTime` cvars let a cgame effect spawn; `roll` is uniform in `0.0..1.0`.
#[must_use]
pub fn cgame_vfx_allowed(kind: VfxKind, gore: &GoreSettings, roll: f32) -> bool {
    match kind {
        VfxKind::Gibs => gore.gibs_enabled(),
        VfxKind::BloodImpact => gore.blood_puff_enabled(),
        VfxKind::BulletTracer => gore.tracer_allowed(roll),
        VfxKind::BrassEject => gore.brass_lifetime_secs().is_some(),
        _ => true,
    }
}

/// Xorshift roll in `0.0..1.0` (`random()` for `cg_tracerChance`).
pub fn next_roll(state: &mut u32) -> f32 {
    let mut x = if *state == 0 { 0x9E37_79B9 } else { *state };
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

/// Re-traces an impact at `origin` into the surface along `-normal` (and, failing that, straight
/// down onto the floor) for the struck plane, its exact contact point and `surfaceFlags`.
#[must_use]
pub fn resolve_surface_hit(
    clip: &ClipMap,
    origin: glam::Vec3,
    normal: glam::Vec3,
) -> Option<SurfaceHit> {
    let n = normal.normalize_or_zero();
    let mut probes = Vec::with_capacity(2);
    if n != glam::Vec3::ZERO {
        probes.push((origin + n * 4.0, origin - n * 12.0));
    }
    probes.push((origin + glam::Vec3::Z * 4.0, origin - glam::Vec3::Z * 12.0));
    probes.into_iter().find_map(|(start, end)| {
        let tr = clip.box_trace(start, end, glam::Vec3::ZERO, glam::Vec3::ZERO, 0, MASK_SHOT);
        (tr.fraction < 1.0 && !tr.start_solid).then_some(SurfaceHit {
            pos: tr.end_pos,
            normal: tr.plane_normal,
            surface_flags: tr.surface_flags,
        })
    })
}

/// Drops `origin` onto the floor below it (within `depth` units): footprints and blood
/// (`CG_AddBloodSplat`: "drop one on the ground").
#[must_use]
pub fn ground_hit(clip: &ClipMap, origin: glam::Vec3, depth: f32) -> Option<SurfaceHit> {
    let start = origin + glam::Vec3::Z * 4.0;
    let tr = clip.box_trace(
        start,
        origin - glam::Vec3::Z * depth,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        MASK_SHOT,
    );
    (tr.fraction < 1.0 && !tr.start_solid).then_some(SurfaceHit {
        pos: tr.end_pos,
        normal: tr.plane_normal,
        surface_flags: tr.surface_flags,
    })
}

/// Where a bullet from `start` to `end` meets water (`CG_Bullet` water check).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterCrossing {
    /// Water surface point (Z-up), if the path crosses the surface.
    pub surface: Option<glam::Vec3>,
    /// Submerged segment for the bubble trail.
    pub bubbles: Option<(glam::Vec3, glam::Vec3)>,
    /// The impact itself is under water: no wall mark / sparks (`PS_FX_WATER`).
    pub impact_in_water: bool,
}

/// `CG_Bullet` / `CG_BubbleTrail` water handling for a shot `start -> end`.
#[must_use]
pub fn water_crossing(clip: &ClipMap, start: glam::Vec3, end: glam::Vec3) -> Option<WaterCrossing> {
    let in_start = clip.point_contents(start, 0) & CONTENTS_WATER != 0;
    let in_end = clip.point_contents(end, 0) & CONTENTS_WATER != 0;
    let surface_between = |from: glam::Vec3, to: glam::Vec3| {
        let tr = clip.box_trace(from, to, glam::Vec3::ZERO, glam::Vec3::ZERO, 0, MASK_WATER);
        (tr.fraction < 1.0).then_some(tr.end_pos)
    };
    match (in_start, in_end) {
        (true, true) => Some(WaterCrossing {
            surface: None,
            bubbles: Some((start, end)),
            impact_in_water: true,
        }),
        (true, false) => {
            let surface = surface_between(end, start);
            Some(WaterCrossing {
                surface,
                bubbles: surface.map(|s| (start, s)),
                impact_in_water: false,
            })
        }
        (false, true) => {
            let surface = surface_between(start, end);
            Some(WaterCrossing {
                surface,
                bubbles: surface.map(|s| (s, end)),
                impact_in_water: true,
            })
        }
        (false, false) => None,
    }
}

/// `true` for the cgame's fire tints (explosions); rubble / debris use material colours.
#[must_use]
pub fn is_fire_tint(color: [f32; 4]) -> bool {
    color[0] >= 0.9 && (0.45..=0.8).contains(&color[1]) && color[2] <= 0.4
}

/// `true` for the cgame's bullet-spark tint (`CG_Bullet` impacts) as opposed to material debris.
#[must_use]
pub fn is_spark_tint(color: [f32; 4]) -> bool {
    color[0] >= 0.95 && color[1] >= 0.8 && color[2] <= 0.55
}

/// Explosion kind and world radius for a cgame blast multiplier (`radius / 128 *
/// scale_factor == scale`, so the rendered blast matches the cgame's multiplier).
#[must_use]
pub fn explosion_for_scale(kind: VfxKind, scale: f32) -> (ExplosionKind, f32) {
    let ordnance = if kind == VfxKind::MortarBlast {
        ExplosionKind::Artillery
    } else {
        ExplosionKind::from_cgame_scale(scale)
    };
    let scale = if scale > 0.0 { scale } else { 1.0 };
    (
        ordnance,
        BASE_BLAST_RADIUS * scale / ordnance.scale_factor(),
    )
}

/// Weapon (`weapon_t`) held by `entity_num`.
fn shooter_weapon(ctx: &VfxRouteCtx<'_>, entity_num: i32) -> u16 {
    let weapon = if entity_num == ctx.local.client_num {
        ctx.local.weapon
    } else {
        ctx.entities
            .iter()
            .find(|e| e.number == entity_num)
            .map_or(0, |e| e.weapon)
    };
    u16::try_from(weapon).unwrap_or(0)
}

/// Yaw (degrees) of the player standing closest to `origin` (footprint heading).
fn nearest_player_yaw(ctx: &VfxRouteCtx<'_>, origin: glam::Vec3) -> Option<f32> {
    const ET_PLAYER: i32 = 1;
    let mut best = (ctx.local.origin.distance_squared(origin), ctx.local.yaw);
    for e in ctx.entities.iter().filter(|e| e.e_type == ET_PLAYER) {
        let d = e.origin.distance_squared(origin);
        if d < best.0 {
            best = (d, e.angles.y);
        }
    }
    (best.0 < 64.0 * 64.0).then_some(best.1)
}

/// Muzzle `tag_flash` within [`TRACER_TAG_SNAP`] of `start` (Bevy space).
fn snap_to_muzzle(anchors: Option<&MuzzleAnchors>, start: Vec3) -> Vec3 {
    let Some(anchors) = anchors else {
        return start;
    };
    anchors
        .entities
        .values()
        .map(|(p, _)| *p)
        .chain(anchors.first_person.map(|(_, p, _)| p))
        .filter(|p| p.distance(start) < TRACER_TAG_SNAP)
        .min_by(|a, b| a.distance(start).total_cmp(&b.distance(start)))
        .unwrap_or(start)
}

fn splash(pos: glam::Vec3, radius: f32, duration_sec: f32) -> WaterSplashEvent {
    WaterSplashEvent {
        pos: et_pos_to_bevy(pos),
        normal: Vec3::Y,
        radius,
        duration_sec,
        color: [0.85, 0.92, 1.0, 0.8],
    }
}

/// Routes one frame of cgame VFX / decal output.
#[must_use]
pub fn route_cgame_vfx(out: &CGameOutput, ctx: &VfxRouteCtx<'_>, rng: &mut u32) -> RoutedVfx {
    let mut routed = RoutedVfx::default();
    let gore = &ctx.gore;
    let clip = ctx.clip;

    // `CG_Bullet` water check first: impacts under water splash instead of marking the wall.
    let mut submerged_impacts: Vec<glam::Vec3> = Vec::new();
    for ev in out.vfx.iter().filter(|e| e.kind == VfxKind::BulletTracer) {
        let (start, end) = (ev.origin, ev.direction_or_end);
        if end == glam::Vec3::ZERO || start.distance_squared(end) < 1.0 {
            continue;
        }
        let Some(crossing) = clip.and_then(|c| water_crossing(c, start, end)) else {
            continue;
        };
        if let Some(surface) = crossing.surface {
            routed.splashes.push(splash(surface, 12.0, 0.45));
        }
        if let Some((a, b)) = crossing.bubbles {
            routed.vfx.push(SpawnVfxEvent::BubbleTrail {
                start: et_pos_to_bevy(a),
                end: et_pos_to_bevy(b),
            });
        }
        if crossing.impact_in_water {
            submerged_impacts.push(end);
        }
    }
    let submerged = |p: glam::Vec3| {
        submerged_impacts
            .iter()
            .any(|s| s.distance_squared(p) < 16.0)
    };

    for ev in &out.vfx {
        if !cgame_vfx_allowed(ev.kind, gore, next_roll(rng)) {
            continue;
        }
        let pos = et_pos_to_bevy(ev.origin);
        let dir = et_dir_to_bevy(ev.direction_or_end);
        let spawn = match ev.kind {
            VfxKind::MuzzleFlash | VfxKind::FlameStream => {
                // Shooter from the paired `EV_FIRE_WEAPON` sound; the flash rides its `tag_flash`.
                let shooter = crate::render::weapons::muzzle_flash_shooter(out, ev.origin);
                let (pos, dir) = shooter
                    .and_then(|n| ctx.anchors.and_then(|a| a.anchor(n)))
                    .unwrap_or((pos, dir));
                if ev.kind == VfxKind::FlameStream {
                    SpawnVfxEvent::FlamethrowerJet { pos, dir }
                } else {
                    SpawnVfxEvent::MuzzleFlash {
                        pos,
                        dir,
                        weapon_id: shooter.map_or(0, |n| shooter_weapon(ctx, n)),
                    }
                }
            }
            VfxKind::BulletTracer | VfxKind::RailTrail => {
                // An unset end point (`origin2` never sent) would streak to the world origin.
                if ev.direction_or_end == glam::Vec3::ZERO {
                    continue;
                }
                let start = if ev.kind == VfxKind::BulletTracer {
                    snap_to_muzzle(ctx.anchors, pos)
                } else {
                    pos
                };
                SpawnVfxEvent::Tracer {
                    start,
                    end: et_pos_to_bevy(ev.direction_or_end),
                    color: Color::srgba(1.0, 0.9, 0.6, 0.8),
                }
            }
            VfxKind::ImpactSparks if !is_spark_tint(ev.color) => SpawnVfxEvent::Debris {
                pos,
                normal: dir,
                color: Color::srgba(ev.color[0], ev.color[1], ev.color[2], ev.color[3]),
                scale: ev.scale.max(0.5),
            },
            VfxKind::ImpactSparks => {
                if submerged(ev.origin) {
                    continue;
                }
                let hit = clip.and_then(|c| resolve_surface_hit(c, ev.origin, ev.direction_or_end));
                if hit.is_some_and(|h| h.surface_flags & (SURF_NOIMPACT | SURF_SKY) != 0) {
                    continue;
                }
                let (pos, normal) = hit.map_or((pos, dir), |h| {
                    (et_pos_to_bevy(h.pos), et_dir_to_bevy(h.normal))
                });
                SpawnVfxEvent::ImpactSparks {
                    pos,
                    normal,
                    surface: hit.map_or(ImpactSurface::Stone, |h| {
                        impact_surface_from_flags(h.surface_flags)
                    }),
                }
            }
            VfxKind::BloodImpact => SpawnVfxEvent::BloodPuff {
                pos,
                normal: dir,
                scale: ev.scale.max(0.25),
            },
            VfxKind::Gibs => SpawnVfxEvent::GibBurst {
                pos,
                normal: dir,
                scale: ev.scale.max(0.25),
            },
            VfxKind::Explosion | VfxKind::MortarBlast if !is_fire_tint(ev.color) => {
                // `EV_RUBBLE` / `EV_EFFECT` rubble: material debris, never a fireball.
                SpawnVfxEvent::Debris {
                    pos,
                    normal: Vec3::Y,
                    color: Color::srgba(ev.color[0], ev.color[1], ev.color[2], ev.color[3]),
                    scale: ev.scale.max(0.5) * 1.5,
                }
            }
            VfxKind::Explosion | VfxKind::MortarBlast => {
                let (kind, radius) = explosion_for_scale(ev.kind, ev.scale);
                // `PS_FX_WATER`: blasts in water throw a big splash too.
                if clip.is_some_and(|c| c.point_contents(ev.origin, 0) & CONTENTS_WATER != 0) {
                    routed.splashes.push(splash(ev.origin, radius * 0.5, 0.9));
                }
                SpawnVfxEvent::Explosion { pos, radius, kind }
            }
            VfxKind::SmokePlume => {
                // A puff paired with its shooter's sound (`EV_WEAP_OVERHEAT`) rises from the
                // overheated barrel's `tag_flash` and lingers ~3 s.
                let muzzle = crate::render::weapons::muzzle_flash_shooter(out, ev.origin)
                    .and_then(|n| ctx.anchors.and_then(|a| a.anchor(n)));
                let duration = if ev.duration_ms > 0 {
                    ev.duration_ms as f32 / 1000.0
                } else {
                    1.5
                };
                SpawnVfxEvent::SmokePuff {
                    pos: muzzle.map_or(pos, |(p, _)| p),
                    drift: Vec3::Y * 12.0,
                    radius: BASE_PUFF_RADIUS * ev.scale.max(0.1),
                    color: Color::srgba(ev.color[0], ev.color[1], ev.color[2], ev.color[3]),
                    duration_sec: if muzzle.is_some() {
                        duration.max(OVERHEAT_SMOKE_SECS)
                    } else {
                        duration
                    },
                }
            }
            VfxKind::BrassEject => {
                // `CG_MachineGunEjectBrass`: out of the breech, sideways and up.
                let shooter = crate::render::weapons::muzzle_flash_shooter(out, ev.origin);
                let roll = next_roll(rng);
                match shooter.and_then(|n| ctx.anchors.and_then(|a| a.anchor(n))) {
                    Some((muzzle, forward)) => {
                        let forward = forward.normalize_or(Vec3::Z);
                        let right = forward.cross(Vec3::Y).normalize_or(Vec3::X);
                        SpawnVfxEvent::ShellCasing {
                            pos: muzzle - forward * 12.0 + right * 2.0,
                            vel: right * (55.0 + roll * 50.0) + Vec3::Y * (95.0 + roll * 60.0)
                                - forward * 10.0,
                        }
                    }
                    None => SpawnVfxEvent::ShellCasing {
                        pos: pos + Vec3::Y * 16.0,
                        vel: Vec3::new(0.0, 110.0 + roll * 40.0, 0.0) + dir * 60.0,
                    },
                }
            }
            VfxKind::WaterSplash => {
                routed.splashes.push(WaterSplashEvent {
                    pos,
                    normal: if dir.length_squared() > 0.0 {
                        dir
                    } else {
                        Vec3::Y
                    },
                    radius: 16.0 * ev.scale.max(0.25),
                    duration_sec: if ev.duration_ms > 0 {
                        ev.duration_ms as f32 / 1000.0
                    } else {
                        0.4
                    },
                    color: ev.color,
                });
                continue;
            }
        };
        routed.vfx.push(spawn);
    }

    for ev in &out.decals {
        let mut pos = ev.origin;
        let mut normal = ev.normal;
        let mut rotation = None;
        let kind = match ev.kind {
            CgDecalKind::BulletHole | CgDecalKind::BulletHoleMetal => {
                if submerged(ev.origin) {
                    continue;
                }
                let hit = clip.and_then(|c| resolve_surface_hit(c, ev.origin, ev.normal));
                match hit {
                    Some(h) if h.surface_flags & (SURF_NOMARKS | SURF_SKY) != 0 => continue,
                    Some(h) => {
                        pos = h.pos;
                        normal = h.normal;
                        impact_surface_from_flags(h.surface_flags).decal_kind()
                    }
                    None if ev.kind == CgDecalKind::BulletHoleMetal => DecalKind::BulletHoleMetal,
                    None => DecalKind::BulletHole,
                }
            }
            CgDecalKind::BlastScorch => DecalKind::ScorchMark,
            CgDecalKind::BloodSplatter => {
                // `CG_AddBloodSplat`: onto the struck surface, else dropped onto the floor;
                // never left floating at chest height.
                if let Some(clip) = clip {
                    let on_surface = resolve_surface_hit(clip, ev.origin, ev.normal)
                        .filter(|h| h.pos.distance(ev.origin) < 6.0)
                        .or_else(|| ground_hit(clip, ev.origin, 64.0));
                    let Some(h) = on_surface else {
                        continue;
                    };
                    pos = h.pos;
                    normal = h.normal;
                }
                DecalKind::Blood
            }
            CgDecalKind::Footprint => {
                // On the ground plane under the player, heading along the player's yaw.
                if let Some(h) = clip.and_then(|c| ground_hit(c, ev.origin, 64.0)) {
                    pos = h.pos;
                    normal = h.normal;
                }
                rotation = nearest_player_yaw(ctx, ev.origin).map(f32::to_radians);
                DecalKind::Footprint
            }
        };
        routed.decals.push(SpawnDecalEvent {
            pos: et_pos_to_bevy(pos),
            normal: et_dir_to_bevy(normal),
            radius: ev.radius,
            kind,
            rotation,
        });
    }
    routed
}

#[cfg(test)]
mod tests {
    use etgold_cgame::{CGameDecalEvent, CGameVfxEvent};

    use super::*;

    fn ctx() -> VfxRouteCtx<'static> {
        VfxRouteCtx {
            clip: None,
            gore: GoreSettings {
                tracer_chance: 1.0,
                ..GoreSettings::default()
            },
            anchors: None,
            entities: &[],
            local: LocalShooter::default(),
        }
    }

    fn vfx(kind: VfxKind, scale: f32, color: [f32; 4]) -> CGameVfxEvent {
        CGameVfxEvent {
            kind,
            origin: glam::Vec3::new(10.0, 20.0, 30.0),
            direction_or_end: glam::Vec3::Z,
            scale,
            color,
            duration_ms: 900,
        }
    }

    #[test]
    fn surface_flags_follow_the_sound_surface_table() {
        assert_eq!(
            impact_surface_from_flags(SURF_METAL | SURF_WOOD),
            ImpactSurface::Metal
        );
        assert_eq!(impact_surface_from_flags(SURF_WOOD), ImpactSurface::Wood);
        assert_eq!(impact_surface_from_flags(SURF_GRASS), ImpactSurface::Dirt);
        assert_eq!(impact_surface_from_flags(SURF_GRAVEL), ImpactSurface::Dirt);
        assert_eq!(impact_surface_from_flags(SURF_GLASS), ImpactSurface::Glass);
        assert_eq!(impact_surface_from_flags(SURF_SNOW), ImpactSurface::Snow);
        assert_eq!(
            impact_surface_from_flags(SURF_CARPET),
            ImpactSurface::Carpet
        );
        assert_eq!(impact_surface_from_flags(0), ImpactSurface::Stone);
        assert_eq!(ImpactSurface::Wood.decal_kind(), DecalKind::BulletHoleWood);
        assert_eq!(
            ImpactSurface::Glass.decal_kind(),
            DecalKind::BulletHoleGlass
        );
    }

    #[test]
    fn blast_multipliers_become_world_radii_and_ordnance() {
        // #270: `1.5` must no longer be read as a 1.5-unit radius (0.45x crush).
        let (kind, radius) = explosion_for_scale(VfxKind::Explosion, 1.5);
        assert_eq!(kind, ExplosionKind::Satchel);
        assert!((radius / 128.0 * kind.scale_factor() - 1.5).abs() < 1e-4);
        assert_eq!(
            explosion_for_scale(VfxKind::Explosion, 1.0).0,
            ExplosionKind::Grenade
        );
        assert_eq!(
            explosion_for_scale(VfxKind::Explosion, 1.75).0,
            ExplosionKind::Dynamite
        );
        assert_eq!(
            explosion_for_scale(VfxKind::Explosion, 2.25).0,
            ExplosionKind::Airstrike
        );
        let (kind, radius) = explosion_for_scale(VfxKind::MortarBlast, 2.2);
        assert_eq!(kind, ExplosionKind::Artillery);
        assert!(radius > 128.0);
    }

    #[test]
    fn rubble_smoke_and_unset_tracers_route_to_the_right_effects() {
        let mut out = CGameOutput::default();
        // EV_RUBBLE: material tint, not fire.
        out.vfx
            .push(vfx(VfxKind::MortarBlast, 1.3, [0.65, 0.6, 0.52, 0.9]));
        out.vfx
            .push(vfx(VfxKind::Explosion, 1.5, [1.0, 0.65, 0.2, 1.0]));
        // EV_WEAP_OVERHEAT steam: small, non-tactical.
        out.vfx
            .push(vfx(VfxKind::SmokePlume, 0.4, [0.85, 0.85, 0.85, 0.65]));
        // EV_SHARD glass debris keeps its colour.
        out.vfx
            .push(vfx(VfxKind::ImpactSparks, 1.1, [0.85, 0.92, 1.0, 0.9]));
        // EV_BULLET with an unset end point must not streak to the world origin.
        let mut tracer = vfx(VfxKind::BulletTracer, 1.0, [1.0, 0.9, 0.6, 0.9]);
        tracer.direction_or_end = glam::Vec3::ZERO;
        out.vfx.push(tracer);
        let routed = route_cgame_vfx(&out, &ctx(), &mut 1);
        assert!(matches!(routed.vfx[0], SpawnVfxEvent::Debris { .. }));
        assert!(matches!(
            routed.vfx[1],
            SpawnVfxEvent::Explosion {
                kind: ExplosionKind::Satchel,
                radius,
                ..
            } if radius > 100.0
        ));
        match routed.vfx[2] {
            SpawnVfxEvent::SmokePuff { radius, .. } => {
                assert!(radius < 16.0, "overheat steam stays small ({radius})");
            }
            ref other => panic!("smoke plume routed to {other:?}"),
        }
        assert!(matches!(routed.vfx[3], SpawnVfxEvent::Debris { .. }));
        assert_eq!(routed.vfx.len(), 4, "the unset tracer is dropped");
    }

    #[test]
    fn decals_keep_rotation_for_footprints_only() {
        let mut out = CGameOutput::default();
        out.decals.push(CGameDecalEvent {
            kind: CgDecalKind::Footprint,
            origin: glam::Vec3::new(0.0, 0.0, 0.0),
            normal: glam::Vec3::Z,
            radius: 6.0,
        });
        out.decals.push(CGameDecalEvent {
            kind: CgDecalKind::BulletHole,
            origin: glam::Vec3::new(0.0, 0.0, 0.0),
            normal: glam::Vec3::X,
            radius: 3.0,
        });
        let mut c = ctx();
        c.local.yaw = 90.0;
        let routed = route_cgame_vfx(&out, &c, &mut 1);
        assert_eq!(routed.decals[0].kind, DecalKind::Footprint);
        let rot = routed.decals[0].rotation.expect("footprint heading");
        assert!((rot - std::f32::consts::FRAC_PI_2).abs() < 1e-4);
        assert_eq!(routed.decals[1].rotation, None);
    }

    #[test]
    fn spark_and_fire_tints_are_recognised() {
        assert!(is_spark_tint([1.0, 0.85, 0.4, 1.0]));
        assert!(!is_spark_tint([0.72, 0.66, 0.56, 0.95]));
        assert!(is_fire_tint([1.0, 0.65, 0.2, 1.0]));
        assert!(!is_fire_tint([0.65, 0.6, 0.52, 0.9]));
    }
}
