//! Converts cgame VFX / decal output (`CGameOutput::vfx` / `::decals`, native Z-up) into the
//! client's Bevy-space [`SpawnVfxEvent`] / [`SpawnDecalEvent`] / [`WaterSplashEvent`] messages,
//! doing the client-side half of ET:Legacy `CG_Bullet` / `CG_MissileHitWall`:
//!
//! - impacts are re-traced against the BSP so marks and sparks sit flush on the struck plane
//!   and take its `surfaceFlags` material (`CG_GetSoundSurfaceIndex`), honouring
//!   `SURF_NOMARKS` / `SURF_NOIMPACT` / `SURF_SKY`;
//! - bullet paths crossing `CONTENTS_WATER` splash on the water surface and leave bubble trails
//!   instead of marking the submerged wall;
//! - players entering or leaving water (`EV_WATER_TOUCH` / `_LEAVE` / `_UNDER` / `_CLEAR`) splash
//!   on the surface they cross, sized by how fast they are moving, and drip once they are out;
//! - tracers start at the shooter's `tag_flash` (`CG_SpawnTracer`) and are skipped when the cgame
//!   hands an unset (`0,0,0`) end point;
//! - the cgame's blast multiplier (`scale`) becomes a world radius and [`ExplosionKind`], and
//!   non-fire tints (`EV_RUBBLE`, debris) become material debris instead of fireballs;
//! - non-tactical smoke (`EV_SMOKE`, overheat steam, dust) becomes tinted, non-occluding puffs;
//! - brass ejects sideways from the shooter's weapon, footprints and blood land on the ground.

mod brass;
mod muzzle;
#[cfg(test)]
mod tests;
mod water;

use bevy::prelude::*;
use etgold_cgame::bg_public::{EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_ZOOMING, ET_PLAYER};
use etgold_cgame::cursor_hints::{
    HINT_BUILD, HINT_CONSTRUCTIBLE, HINT_DISARM, HINT_DYNAMITE, HINT_LANDMINE,
};
use etgold_cgame::{
    CGameOutput, DecalKind as CgDecalKind, InterpolatedEntity, ShotHand, VfxKind, WeaponId,
};
use etgold_physics::ClipMap;
use etgold_physics::contents::{
    MASK_SHOT, SURF_CARPET, SURF_GLASS, SURF_GRASS, SURF_GRAVEL, SURF_METAL, SURF_NOIMPACT,
    SURF_NOMARKS, SURF_SKY, SURF_SNOW, SURF_WOOD,
};

use brass::{EjectedBrass, brass_shot, brass_shot_for_hand, eject_brass};
use muzzle::{
    TRACER_TAG_SNAP, resolve_flash_shooter, resolve_muzzle_pose, resolve_muzzle_pose_for_hand,
    snap_to_muzzle, tool_spark_pose,
};
pub use muzzle::{clamp_first_person_tracer_start, fallback_local_muzzle_pose};
use water::{
    route_blast_water_splash, route_water_transition, underwater_blast_probe, water_surface_above,
    water_surface_below,
};
pub(crate) use water::{route_bullet_water_splash, water_crossing};

use crate::render::coords::et_to_bevy_pos;
use crate::render::splash::{SplashStyle, WaterSplashEvent};
use crate::render::weapons::MuzzleAnchors;
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::gore::GoreSettings;
use crate::vfx::particles::{BrassModel, ExplosionKind, ImpactSurface, SpawnVfxEvent};

/// `WP_PLIERS` (engineer build / repair / arm / disarm tool).
pub const WP_PLIERS: u16 = WeaponId::Pliers.as_i32() as u16;

/// Returns `true` when `server_cursor_hint` indicates an active Engineer pliers interaction
/// (`HINT_BUILD`, `HINT_DISARM`, `HINT_DYNAMITE`, `HINT_CONSTRUCTIBLE`, `HINT_LANDMINE`).
/// Pliers should only emit repair/construction sparks while actually interacting with one of
/// these targets, never when swung in empty air or clicked against ordinary geometry.
#[must_use]
const fn is_pliers_interaction_hint(hint: i32) -> bool {
    matches!(
        hint,
        HINT_BUILD | HINT_DISARM | HINT_DYNAMITE | HINT_CONSTRUCTIBLE | HINT_LANDMINE
    )
}

/// Returns `true` for non-firearm tools, melee weapons, throwables, supplies, and optics that
/// must never emit gunfire muzzle flashes or blinding dynamic muzzle lights.
#[must_use]
pub const fn is_non_firearm_weapon(weapon_id: u16) -> bool {
    use WeaponId as W;
    matches!(
        WeaponId::from_i32(weapon_id as i32),
        Some(
            W::Knife
                | W::GrenadeLauncher
                | W::GrenadePineapple
                | W::MedicSyringe
                | W::AmmoPack
                | W::Artillery
                | W::Dynamite
                | W::Medpack
                | W::Binoculars
                | W::Pliers
                | W::SmokeMarker
                | W::Landmine
                | W::Satchel
                | W::SatchelDet
                | W::SmokeGrenade
                | W::Adrenaline
                | W::KnifeKabar
        )
    )
}

/// Radius of the standard (`scale_factor == 1`) blast passed to [`SpawnVfxEvent::Explosion`].
const BASE_BLAST_RADIUS: f32 = 128.0;

/// Barrel smoke lifetime after an overheat.
const OVERHEAT_SMOKE_SECS: f32 = 3.0;

/// World size of a `scale == 1` non-tactical smoke puff.
const BASE_PUFF_RADIUS: f32 = 32.0;

/// Maximum `CGameVfxEvent::scale` on `VfxKind::ImpactSparks` routed as a subtle melee knife
/// surface hit (`SpawnVfxEvent::MeleeImpact`, `melee.particle`) rather than a firearm bullet hit.
const MELEE_IMPACT_SCALE_MAX: f32 = 0.35;

/// The local client as seen by the routing (predicted playerstate + live camera).
#[derive(Debug, Clone, Copy)]
pub struct LocalShooter {
    pub client_num: i32,
    pub weapon: i32,
    /// Z-up player origin (`ps.origin`).
    pub origin: glam::Vec3,
    /// Z-up live camera eye origin (`CameraUpdate::origin` or `ps.origin + viewheight`).
    pub eye: glam::Vec3,
    /// Live camera view angles `[pitch, yaw, roll]` in degrees.
    pub view_angles: glam::Vec3,
    /// Z-up predicted player velocity (`ps.velocity`).
    pub velocity: glam::Vec3,
    /// View yaw (degrees).
    pub yaw: f32,
    /// Whether the local view is first-person (`!third_person`).
    pub first_person: bool,
    /// Previous frame's `(eye, view_angles)` used when `sync_viewmodel_system` recorded
    /// `MuzzleAnchors::first_person` / `first_person_brass`, for zero-lag re-projection.
    pub prev_camera: Option<(glam::Vec3, glam::Vec3)>,
    /// Predicted `ps.server_cursor_hint` (gates `WP_PLIERS` sparks to real objective interactions).
    pub server_cursor_hint: i32,
    /// Predicted `ps.e_flags` (detects stationary MG42 / AA guns that fire from world barrels).
    pub e_flags: i32,
}

impl Default for LocalShooter {
    fn default() -> Self {
        Self {
            client_num: 0,
            weapon: 0,
            origin: glam::Vec3::ZERO,
            eye: glam::Vec3::ZERO,
            view_angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            yaw: 0.0,
            first_person: true,
            prev_camera: None,
            server_cursor_hint: 0,
            e_flags: 0,
        }
    }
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

impl RoutedVfx {
    /// Clears all routed message buffers while retaining their allocated capacity.
    pub fn clear(&mut self) {
        self.vfx.clear();
        self.decals.clear();
        self.splashes.clear();
    }
}

/// Binary-searches `entities` (sorted by `InterpolatedEntity::number`) for `number`.
#[inline]
pub(super) fn find_entity(
    entities: &[InterpolatedEntity],
    number: i32,
) -> Option<&InterpolatedEntity> {
    entities
        .binary_search_by_key(&number, |e| e.number)
        .ok()
        .map(|idx| &entities[idx])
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
    let along_normal = (n != glam::Vec3::ZERO).then_some((origin + n * 4.0, origin - n * 12.0));
    let down = (origin + glam::Vec3::Z * 4.0, origin - glam::Vec3::Z * 12.0);
    along_normal
        .into_iter()
        .chain([down])
        .find_map(|(start, end)| {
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

/// `true` for the cgame's fire tints (explosions); rubble / debris use material colours.
#[must_use]
pub fn is_fire_tint(color: [f32; 4]) -> bool {
    color[0] >= 0.9 && (0.45..=0.8).contains(&color[1]) && color[2] <= 0.4
}

/// `true` for the cgame's pure ambient/electric/gun spark tint (`EV_SPARKS`,
/// `EV_SPARKS_ELECTRIC`, `EV_GUNSPARKS`) that should always spawn sparks rather than re-tracing
/// into BSP surface dust/debris.
#[must_use]
pub fn is_pure_spark_tint(color: [f32; 4]) -> bool {
    color[0] >= 0.95 && color[1] >= 0.9 && (0.6..=0.85).contains(&color[2])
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
        ExplosionKind::Mortar
    } else {
        ExplosionKind::from_cgame_scale(scale)
    };
    let scale = if scale > 0.0 { scale } else { 1.0 };
    (
        ordnance,
        BASE_BLAST_RADIUS * scale / ordnance.scale_factor(),
    )
}

/// `eFlags` of `entity_num` from interpolated entities or the local first-person brass record.
fn shooter_e_flags(ctx: &VfxRouteCtx<'_>, entity_num: i32) -> i32 {
    if entity_num == ctx.local.client_num
        && let Some(fp) = ctx
            .anchors
            .and_then(|a| a.first_person_brass)
            .filter(|b| b.client == entity_num)
    {
        return fp.e_flags;
    }
    find_entity(ctx.entities, entity_num).map_or(0, |e| e.e_flags)
}

/// Weapon (`weapon_t`) held by `entity_num`.
fn shooter_weapon(ctx: &VfxRouteCtx<'_>, entity_num: i32) -> u16 {
    let weapon = if entity_num == ctx.local.client_num {
        ctx.local.weapon
    } else {
        find_entity(ctx.entities, entity_num).map_or(0, |e| e.weapon)
    };
    u16::try_from(weapon).unwrap_or(0)
}

/// The player closest to `origin` within 64 units: `Some(None)` for the local player,
/// `Some(Some(entity))` for another player entity.
fn nearest_player<'a>(
    ctx: &VfxRouteCtx<'a>,
    origin: glam::Vec3,
) -> Option<Option<&'a InterpolatedEntity>> {
    let mut best = (ctx.local.origin.distance_squared(origin), None);
    for e in ctx.entities.iter().filter(|e| e.e_type == ET_PLAYER) {
        let d = e.origin.distance_squared(origin);
        if d < best.0 {
            best = (d, Some(e));
        }
    }
    (best.0 < 64.0 * 64.0).then_some(best.1)
}

/// `WP_PLIERS` repair sparks, only while `shooter` (the local player) is actually interacting
/// with a buildable, repairable, dynamite or landmine target (`server_cursor_hint`), never in
/// mid-air.
fn push_pliers_sparks(
    routed: &mut RoutedVfx,
    ctx: &VfxRouteCtx<'_>,
    shooter: Option<i32>,
    origin: glam::Vec3,
) {
    if shooter == Some(ctx.local.client_num)
        && is_pliers_interaction_hint(ctx.local.server_cursor_hint)
    {
        let (pos, normal) = tool_spark_pose(ctx, shooter, origin);
        routed.vfx.push(SpawnVfxEvent::ToolSparks { pos, normal });
    }
}

fn shell_casing(brass: EjectedBrass) -> SpawnVfxEvent {
    SpawnVfxEvent::ShellCasing {
        pos: et_to_bevy_pos(brass.pos),
        vel: et_to_bevy_pos(brass.vel),
        model: brass.model,
    }
}

/// Generic small-calibre casing for a shot without a `.weap` brass record: out of the side of
/// the `muzzle` `(pos, forward)` when known, else straight up from `fallback_pos` (plus
/// `fallback_vel`). `roll` is uniform in `0.0..1.0`.
fn fallback_casing(
    ctx: &VfxRouteCtx<'_>,
    shooter: Option<i32>,
    muzzle: Option<(Vec3, Vec3)>,
    fallback_pos: Vec3,
    fallback_vel: Vec3,
    roll: f32,
) -> SpawnVfxEvent {
    let carrier_vel = if shooter == Some(ctx.local.client_num) {
        et_to_bevy_pos(ctx.local.velocity)
    } else {
        Vec3::ZERO
    };
    match muzzle {
        Some((muzzle, forward)) => {
            let forward = forward.normalize_or(Vec3::Z);
            let right = forward.cross(Vec3::Y).normalize_or(Vec3::X);
            SpawnVfxEvent::ShellCasing {
                pos: muzzle - forward * 12.0 + right * 2.0,
                vel: right * (55.0 + roll * 50.0) + Vec3::Y * (95.0 + roll * 60.0) - forward * 10.0
                    + carrier_vel,
                model: BrassModel::SmallGun,
            }
        }
        None => SpawnVfxEvent::ShellCasing {
            pos: fallback_pos + Vec3::Y * 16.0,
            vel: Vec3::new(0.0, 110.0 + roll * 40.0, 0.0) + fallback_vel + carrier_vel,
            model: BrassModel::SmallGun,
        },
    }
}

/// Cgame event duration in seconds, `default_sec` when unset.
fn event_duration_secs(duration_ms: i32, default_sec: f32) -> f32 {
    if duration_ms > 0 {
        duration_ms as f32 / 1000.0
    } else {
        default_sec
    }
}

/// Routes one frame of cgame VFX / decal output.
#[must_use]
pub fn route_cgame_vfx(out: &CGameOutput, ctx: &VfxRouteCtx<'_>, rng: &mut u32) -> RoutedVfx {
    let mut routed = RoutedVfx::default();
    route_cgame_vfx_into(out, ctx, rng, &mut routed);
    routed
}

/// Routes one frame of cgame VFX / decal output into a reusable [`RoutedVfx`] buffer.
pub fn route_cgame_vfx_into(
    out: &CGameOutput,
    ctx: &VfxRouteCtx<'_>,
    rng: &mut u32,
    routed: &mut RoutedVfx,
) {
    routed.clear();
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
        let shot_dir = (end - start).normalize_or_zero();
        if let Some(surface) = crossing.surface {
            let scale = if crossing.exiting { 0.7 } else { 1.0 };
            route_bullet_water_splash(
                &mut routed.vfx,
                &mut routed.splashes,
                surface,
                crossing.surface_normal,
                shot_dir,
                scale,
            );
        }
        if let Some((exit_pos, exit_normal)) = crossing.exit_surface {
            route_bullet_water_splash(
                &mut routed.vfx,
                &mut routed.splashes,
                exit_pos,
                exit_normal,
                shot_dir,
                0.7,
            );
        }
        if let Some((a, b)) = crossing.bubbles {
            routed.vfx.push(SpawnVfxEvent::BubbleTrail {
                start: et_to_bevy_pos(a),
                end: et_to_bevy_pos(b),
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

    // #387 / #399 / #411: route explicit per-shot presentation records directly using shooter,
    // event-time weapon, firing hand, and `eFlags` (no position-matching guesswork).
    let has_explicit_shots = !out.shots.is_empty();
    let mut explicit_flame_origins: Vec<glam::Vec3> = Vec::new();
    for shot in &out.shots {
        // `cg_weapons.c:1361, 4776`: suppress weapon fire presentation & brass while `EF_ZOOMING`.
        if shot.e_flags & EF_ZOOMING != 0 {
            continue;
        }
        let shooter = shot.shooter_entity_num;
        let weapon_id = u16::try_from(shot.weapon.as_i32()).unwrap_or(0);
        let left_hand = shot.hand == ShotHand::AkimboLeft;
        let is_flame = shot.weapon == WeaponId::Flamethrower;
        if is_flame {
            explicit_flame_origins.push(shot.origin);
        } else {
            if weapon_id == WP_PLIERS {
                push_pliers_sparks(routed, ctx, Some(shooter), shot.origin);
                continue;
            }
            if is_non_firearm_weapon(weapon_id) {
                continue;
            }
            if gore.brass_lifetime_secs().is_some() {
                if let Some(brass_in) = brass_shot_for_hand(
                    ctx,
                    shooter,
                    left_hand,
                    Some(shot.weapon.as_i32()),
                    Some(shot.e_flags),
                    shot.mounted,
                ) {
                    let brass = eject_brass(&brass_in, || next_roll(rng));
                    routed.vfx.push(shell_casing(brass));
                } else if shot.mounted || shot.weapon.def().clip_size > 1 {
                    let roll = next_roll(rng);
                    routed.vfx.push(fallback_casing(
                        ctx,
                        Some(shooter),
                        resolve_muzzle_pose_for_hand(ctx, shooter, left_hand),
                        et_to_bevy_pos(shot.origin),
                        Vec3::ZERO,
                        roll,
                    ));
                }
            }
        }
        let (pos, dir) = resolve_muzzle_pose_for_hand(ctx, shooter, left_hand)
            .unwrap_or_else(|| (et_to_bevy_pos(shot.origin), et_to_bevy_pos(glam::Vec3::X)));
        let follow_local_muzzle = shooter == ctx.local.client_num && ctx.local.first_person;
        if is_flame {
            routed.vfx.push(SpawnVfxEvent::FlamethrowerJet {
                pos,
                dir,
                follow_local_muzzle,
            });
        } else {
            routed.vfx.push(SpawnVfxEvent::MuzzleFlash {
                pos,
                dir,
                weapon_id,
                follow_local_muzzle,
            });
        }
    }

    for ev in &out.vfx {
        if !cgame_vfx_allowed(ev.kind, gore, next_roll(rng)) {
            continue;
        }
        let is_mortar_efx_flash = ev.kind == VfxKind::MuzzleFlash
            && ev.scale >= 1.3
            && ev.color == [1.0, 1.0, 1.0, 1.0]
            && resolve_flash_shooter(out, ctx, ev.origin).is_none();
        if has_explicit_shots && !is_mortar_efx_flash {
            match ev.kind {
                VfxKind::MuzzleFlash | VfxKind::BrassEject => continue,
                VfxKind::FlameStream => {
                    if let Some(idx) = explicit_flame_origins.iter().position(|o| *o == ev.origin) {
                        explicit_flame_origins.swap_remove(idx);
                        continue;
                    }
                }
                _ => {}
            }
        }
        let pos = et_to_bevy_pos(ev.origin);
        let dir = et_to_bevy_pos(ev.direction_or_end);
        let spawn = match ev.kind {
            VfxKind::MuzzleFlash if is_mortar_efx_flash => SpawnVfxEvent::MortarFlash {
                pos,
                normal: dir,
                scale: ev.scale,
            },
            VfxKind::MuzzleFlash | VfxKind::FlameStream => {
                // Legacy fallback when `out.shots` is absent (synthetic tests or map flame traps).
                let shooter = resolve_flash_shooter(out, ctx, ev.origin);
                if shooter.is_some_and(|n| shooter_e_flags(ctx, n) & EF_ZOOMING != 0) {
                    continue;
                }
                let weapon_id = shooter.map_or(0, |n| shooter_weapon(ctx, n));
                if ev.kind == VfxKind::MuzzleFlash {
                    if weapon_id == WP_PLIERS {
                        push_pliers_sparks(routed, ctx, shooter, ev.origin);
                        continue;
                    }
                    if is_non_firearm_weapon(weapon_id) {
                        continue;
                    }
                }
                // `CG_FireWeapon`: `weap->ejectBrassFunc` of the shooter's `.weap`.
                if ev.kind == VfxKind::MuzzleFlash
                    && gore.brass_lifetime_secs().is_some()
                    && let Some(shot) = shooter.and_then(|n| brass_shot(ctx, n))
                {
                    let brass = eject_brass(&shot, || next_roll(rng));
                    routed.vfx.push(shell_casing(brass));
                }
                let (pos, dir) = shooter
                    .and_then(|n| resolve_muzzle_pose(ctx, n))
                    .unwrap_or((pos, dir));
                let follow_local_muzzle =
                    shooter == Some(ctx.local.client_num) && ctx.local.first_person;
                if ev.kind == VfxKind::FlameStream {
                    SpawnVfxEvent::FlamethrowerJet {
                        pos,
                        dir,
                        follow_local_muzzle,
                    }
                } else {
                    SpawnVfxEvent::MuzzleFlash {
                        pos,
                        dir,
                        weapon_id,
                        follow_local_muzzle,
                    }
                }
            }
            VfxKind::BulletTracer | VfxKind::RailTrail => {
                // An unset end point (`origin2` never sent) would streak to the world origin.
                if ev.direction_or_end == glam::Vec3::ZERO {
                    continue;
                }
                let end = et_to_bevy_pos(ev.direction_or_end);
                let mut local_muzzle_hand = None;
                let start = if ev.kind == VfxKind::BulletTracer {
                    let on_stationary_gun =
                        ctx.local.e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE) != 0;
                    let local_shot = ctx.local.first_person
                        && (ev.origin.distance_squared(ctx.local.origin)
                            < TRACER_TAG_SNAP * TRACER_TAG_SNAP
                            || ev.origin.distance_squared(ctx.local.eye)
                                < TRACER_TAG_SNAP * TRACER_TAG_SNAP);
                    if local_shot && on_stationary_gun {
                        // Stationary MG42 / AA gun has no first-person viewmodel; cgame already
                        // supplies the exact world-space barrel tip.
                        pos
                    } else if local_shot
                        && let Some((muzzle, _)) = resolve_muzzle_pose(ctx, ctx.local.client_num)
                    {
                        let left_hand = ctx
                            .anchors
                            .is_some_and(|a| a.akimbo_fire(ctx.local.client_num));
                        local_muzzle_hand = Some(left_hand);
                        clamp_first_person_tracer_start(et_to_bevy_pos(ctx.local.eye), muzzle, end)
                    } else {
                        snap_to_muzzle(ctx.anchors, pos)
                    }
                } else {
                    pos
                };
                SpawnVfxEvent::Tracer {
                    start,
                    end,
                    color: Color::srgba(1.0, 0.9, 0.6, 0.8),
                    local_muzzle_hand,
                }
            }
            VfxKind::ImpactSparks if is_pure_spark_tint(ev.color) => {
                SpawnVfxEvent::ToolSparks { pos, normal: dir }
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
                    (et_to_bevy_pos(h.pos), et_to_bevy_pos(h.normal))
                });
                let surface = hit.map_or(ImpactSurface::Stone, |h| {
                    impact_surface_from_flags(h.surface_flags)
                });
                if ev.scale <= MELEE_IMPACT_SCALE_MAX {
                    SpawnVfxEvent::MeleeImpact {
                        pos,
                        normal,
                        surface,
                    }
                } else {
                    SpawnVfxEvent::ImpactSparks {
                        pos,
                        normal,
                        surface,
                    }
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
                // `PS_FX_WATER`: underwater blasts become quenched-flame + rising-bubble ocean
                // explosions and throw a towering geyser + ripples on the open surface above.
                if let Some((clip, water_origin)) = clip.and_then(|c| {
                    underwater_blast_probe(c, ev.origin, ev.direction_or_end).map(|p| (c, p))
                }) {
                    let max_search = (radius * 4.0).clamp(256.0, 768.0);
                    let surface_above = water_surface_above(clip, water_origin, max_search);
                    if let Some((surface, depth)) = surface_above {
                        route_blast_water_splash(routed, surface, radius, kind, depth, true);
                    }
                    SpawnVfxEvent::UnderwaterExplosion {
                        pos,
                        radius,
                        kind,
                        surface_y: surface_above.map(|(s, _)| et_to_bevy_pos(s).y),
                    }
                } else {
                    if let Some((surface, height)) =
                        clip.and_then(|c| water_surface_below(c, ev.origin, radius * 0.45))
                    {
                        route_blast_water_splash(routed, surface, radius, kind, height, false);
                    }
                    let hit =
                        clip.and_then(|c| resolve_surface_hit(c, ev.origin, ev.direction_or_end));
                    let normal = hit
                        .map(|h| et_to_bevy_pos(h.normal))
                        .unwrap_or(dir)
                        .normalize_or(Vec3::Y);
                    let surface = hit.map_or_else(
                        || {
                            if normal.y > 0.6 {
                                ImpactSurface::Dirt
                            } else {
                                ImpactSurface::Stone
                            }
                        },
                        |h| impact_surface_from_flags(h.surface_flags),
                    );
                    SpawnVfxEvent::Explosion {
                        pos,
                        normal,
                        radius,
                        kind,
                        surface,
                    }
                }
            }
            VfxKind::SmokePlume => {
                // A puff paired with its shooter's sound (`EV_WEAP_OVERHEAT`) rises from the
                // overheated barrel's `tag_flash` and lingers ~3 s.
                let muzzle = resolve_flash_shooter(out, ctx, ev.origin)
                    .and_then(|n| resolve_muzzle_pose(ctx, n));
                let duration = event_duration_secs(ev.duration_ms, 1.5);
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
                // `CG_MachineGunEjectBrass`: out of the breech, sideways and up. Shooters with a
                // known `.weap` already ejected their brass with the muzzle flash.
                let shooter = resolve_flash_shooter(out, ctx, ev.origin);
                if shooter.is_some_and(|n| {
                    shooter_e_flags(ctx, n) & EF_ZOOMING != 0
                        || is_non_firearm_weapon(shooter_weapon(ctx, n))
                }) {
                    continue;
                }
                if shooter.is_some_and(|n| {
                    ctx.anchors.is_some_and(|a| {
                        a.third_person_brass.contains_key(&n)
                            || a.first_person_brass.is_some_and(|b| b.client == n)
                    })
                }) {
                    continue;
                }
                let roll = next_roll(rng);
                fallback_casing(
                    ctx,
                    shooter,
                    shooter.and_then(|n| resolve_muzzle_pose(ctx, n)),
                    pos,
                    dir * 60.0,
                    roll,
                )
            }
            VfxKind::WaterSplash => {
                // Dark liquids (`EV_OILPARTICLES`, low luminance) keep a tinted surface ring;
                // actual water splashes (tracerless Sten/MP34 shots, `BulletHitWall`, underwater
                // knife hits, scripted water splashes) spawn a realistic droplet plume + ripples.
                let luma = 0.2126 * ev.color[0] + 0.7152 * ev.color[1] + 0.0722 * ev.color[2];
                if luma >= 0.35 {
                    let shot_dir = if ev.direction_or_end.length_squared() > 0.0 {
                        ev.direction_or_end
                    } else {
                        glam::Vec3::NEG_Z
                    };
                    route_bullet_water_splash(
                        &mut routed.vfx,
                        &mut routed.splashes,
                        ev.origin,
                        glam::Vec3::Z,
                        shot_dir,
                        ev.scale.clamp(0.4, 2.0),
                    );
                } else {
                    routed.splashes.push(WaterSplashEvent {
                        pos,
                        normal: if dir.length_squared() > 0.0 {
                            dir
                        } else {
                            Vec3::Y
                        },
                        radius: 16.0 * ev.scale.max(0.25),
                        duration_sec: event_duration_secs(ev.duration_ms, 0.4),
                        color: ev.color,
                        style: SplashStyle::Ring,
                        delay_sec: 0.0,
                    });
                }
                continue;
            }
            VfxKind::WaterEnter | VfxKind::WaterExit => {
                route_water_transition(routed, ctx, ev, ev.kind == VfxKind::WaterExit);
                continue;
            }
            VfxKind::HealthPickup | VfxKind::AmmoPickup => SpawnVfxEvent::ItemPickup {
                pos,
                health: ev.kind == VfxKind::HealthPickup,
            },
        };
        routed.vfx.push(spawn);
    }

    for ev in &out.decals {
        let mut pos = ev.origin;
        let mut normal = ev.normal;
        let mut rotation = None;
        let kind = match ev.kind {
            CgDecalKind::BulletHole => {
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
                rotation = nearest_player(ctx, ev.origin)
                    .map(|e| e.map_or(ctx.local.yaw, |e| e.angles.y).to_radians());
                DecalKind::Footprint
            }
        };
        routed.decals.push(SpawnDecalEvent {
            pos: et_to_bevy_pos(pos),
            normal: et_to_bevy_pos(normal),
            radius: ev.radius,
            kind,
            rotation,
        });
    }
}
