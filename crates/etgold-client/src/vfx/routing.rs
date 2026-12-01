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

use bevy::prelude::*;
use etgold_cgame::cursor_hints::{
    HINT_BUILD, HINT_CONSTRUCTIBLE, HINT_DISARM, HINT_DYNAMITE, HINT_LANDMINE,
};
use etgold_cgame::{
    CGameOutput, DecalKind as CgDecalKind, InterpolatedEntity, ShotHand, VfxKind, WeaponId,
};
use etgold_physics::ClipMap;
use etgold_physics::contents::{
    CONTENTS_WATER, MASK_SHOT, MASK_WATER, SURF_CARPET, SURF_GLASS, SURF_GRASS, SURF_GRAVEL,
    SURF_METAL, SURF_NOIMPACT, SURF_NOMARKS, SURF_SKY, SURF_SNOW, SURF_WOOD,
};

use crate::render::coords::{bevy_to_et_pos, et_angles_to_bevy_quat};
use crate::render::splash::{SplashStyle, WaterSplashEvent};
use crate::render::weapons::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING, EjectBrassFunc, MuzzleAnchors,
};
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::gore::GoreSettings;
use crate::vfx::particles::{BrassModel, ExplosionKind, ImpactSurface, SpawnVfxEvent};
use crate::vfx::{et_dir_to_bevy, et_pos_to_bevy};

/// `WP_PLIERS` (engineer build / repair / arm / disarm tool).
pub const WP_PLIERS: u16 = 21;

/// Returns `true` when `server_cursor_hint` indicates an active Engineer pliers interaction
/// (`HINT_BUILD`, `HINT_DISARM`, `HINT_DYNAMITE`, `HINT_CONSTRUCTIBLE`, `HINT_LANDMINE`).
/// Pliers should only emit repair/construction sparks while actually interacting with one of
/// these targets, never when swung in empty air or clicked against ordinary geometry.
#[must_use]
pub const fn is_pliers_interaction_hint(hint: i32) -> bool {
    matches!(
        hint,
        HINT_BUILD | HINT_DISARM | HINT_DYNAMITE | HINT_CONSTRUCTIBLE | HINT_LANDMINE
    )
}

/// Returns `true` for non-firearm tools, melee weapons, throwables, supplies, and optics that
/// must never emit gunfire muzzle flashes or blinding dynamic muzzle lights.
#[must_use]
pub const fn is_non_firearm_weapon(weapon_id: u16) -> bool {
    matches!(
        weapon_id,
        1   // WP_KNIFE
        | 4 // WP_GRENADE_LAUNCHER
        | 9 // WP_GRENADE_PINEAPPLE
        | 11 // WP_MEDIC_SYRINGE
        | 12 // WP_AMMO
        | 13 // WP_ARTY
        | 15 // WP_DYNAMITE
        | 19 // WP_MEDKIT
        | 20 // WP_BINOCULARS
        | 21 // WP_PLIERS
        | 22 // WP_SMOKE_MARKER
        | 26 // WP_LANDMINE
        | 27 // WP_SATCHEL
        | 28 // WP_SATCHEL_DET
        | 29 // WP_SMOKE_BOMB
        | 44 // WP_MEDIC_ADRENALINE
        | 48 // WP_KNIFE_KABAR
    )
}

/// `CG_SpawnTracer`: the `tag_flash` replaces the computed muzzle when within this distance.
const TRACER_TAG_SNAP: f32 = 64.0;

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
        }
    }
}

/// Re-projects a viewmodel-attached Bevy-space `(pos, dir)` captured at `(prev_eye_et,
/// prev_angles_deg)` onto the live `(cur_eye_et, cur_angles_deg)` camera pose so first-person
/// muzzle flashes, tracers, and barrel smoke never drift sideways while strafing.
#[must_use]
pub fn reproject_local_pose(
    pos_bevy: Vec3,
    dir_bevy: Vec3,
    prev_eye_et: glam::Vec3,
    prev_angles_deg: glam::Vec3,
    cur_eye_et: glam::Vec3,
    cur_angles_deg: glam::Vec3,
) -> (Vec3, Vec3) {
    let prev_eye = et_pos_to_bevy(prev_eye_et);
    let cur_eye = et_pos_to_bevy(cur_eye_et);
    let prev_rot = et_angles_to_bevy_quat(prev_angles_deg);
    let cur_rot = et_angles_to_bevy_quat(cur_angles_deg);
    let delta_rot = cur_rot * prev_rot.inverse();
    let new_pos = cur_eye + delta_rot * (pos_bevy - prev_eye);
    let new_dir = (delta_rot * dir_bevy).normalize_or_zero();
    (new_pos, new_dir)
}

/// Live camera-relative muzzle fallback (Bevy space) when `MuzzleAnchors::first_person` is not
/// populated (e.g. `cg_drawGun 0`, scoped view, or the very first frame after switching weapons).
#[must_use]
pub fn fallback_local_muzzle_pose(eye_et: glam::Vec3, view_angles_deg: glam::Vec3) -> (Vec3, Vec3) {
    let axis = etgold_models::angles_to_axis(view_angles_deg);
    let muzzle_et = eye_et + axis.x_axis * 24.0 - axis.y_axis * 4.0 - axis.z_axis * 4.0;
    (
        et_pos_to_bevy(muzzle_et),
        et_dir_to_bevy(axis.x_axis).normalize_or(Vec3::NEG_Z),
    )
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

/// One shot's brass ejection inputs (`CG_MachineGunEjectBrass` / `CG_PanzerFaustEjectBrass`),
/// native Z-up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrassShot {
    pub func: EjectBrassFunc,
    pub weapon: i32,
    /// Shooter `eFlags` (mounted guns use the belt-fed branch).
    pub e_flags: i32,
    /// `lerpOrigin`.
    pub origin: glam::Vec3,
    /// `AnglesToAxis(lerpAngles)` (forward, left, up).
    pub axis: glam::Mat3,
    /// `pos.trDelta`.
    pub velocity: glam::Vec3,
    /// First-person `tag_brass` point (offset applied) of the firing hand, `None` in third
    /// person.
    pub first_person: Option<glam::Vec3>,
    /// `thirdPerson.ejectBrassOffset` (forward, left, up).
    pub third_person_offset: glam::Vec3,
    /// The ejection point is under water / slime (`waterScale 0.1`).
    pub in_water: bool,
}

/// An ejected casing (native Z-up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EjectedBrass {
    pub pos: glam::Vec3,
    pub vel: glam::Vec3,
    pub model: BrassModel,
}

/// `CG_MachineGunEjectBrass` / `CG_PanzerFaustEjectBrass` origin, velocity and model;
/// `rand` yields uniform `0.0..1.0` (`crandom() = 2 * (random() - 0.5)`).
#[must_use]
pub fn eject_brass(shot: &BrassShot, mut rand: impl FnMut() -> f32) -> EjectedBrass {
    let mut crandom = || 2.0 * (rand() - 0.5);
    let along = |v: glam::Vec3| shot.axis * v;
    let (pos, local_vel, model) = match shot.func {
        EjectBrassFunc::PanzerFaust => (
            shot.origin + along(shot.third_person_offset),
            glam::Vec3::new(16.0, -200.0, 0.0),
            BrassModel::Panzerfaust,
        ),
        EjectBrassFunc::MachineGun
            if shot.e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK) != 0 =>
        {
            // Belt-fed rounds out of the mounted gun's breech: the first-person tank MG's
            // `tag_brass`, else `origin` (the tank-top gun for tank gunners) plus the offset.
            let tank = shot.e_flags & EF_MOUNTEDTANK != 0;
            let offset = if tank {
                glam::Vec3::new(-11.0, -4.0, -1.0)
            } else {
                glam::Vec3::new(25.0, -4.0, 28.0)
            };
            let vel = glam::Vec3::new(
                -20.0 + 40.0 * crandom(),
                -150.0 + 40.0 * crandom(),
                100.0 + 50.0 * crandom(),
            );
            let pos = match shot.first_person {
                Some(point)
                    if tank && shot.e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE) == 0 =>
                {
                    point
                }
                _ => shot.origin + along(offset),
            };
            (pos, vel, BrassModel::MachineGun)
        }
        EjectBrassFunc::MachineGun => {
            let kind = etgold_physics::weapon_entry(shot.weapon).kind;
            let model = if kind
                & (etgold_physics::weapon::WEAPON_TYPE_MG
                    | etgold_physics::weapon::WEAPON_TYPE_RIFLE)
                != 0
            {
                BrassModel::MachineGun
            } else {
                BrassModel::SmallGun
            };
            let vel = glam::Vec3::new(
                -50.0 + 25.0 * crandom(),
                -100.0 + 40.0 * crandom(),
                200.0 + 50.0 * rand(),
            );
            let pos = shot
                .first_person
                .unwrap_or_else(|| shot.origin + along(shot.third_person_offset));
            (pos, vel, model)
        }
    };
    let water_scale = if shot.in_water { 0.1 } else { 1.0 };
    EjectedBrass {
        pos,
        // Plus the player's velocity so brass doesn't eject in front of the view while strafing.
        vel: along(local_vel) * water_scale + shot.velocity,
        model,
    }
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
    ctx.entities
        .iter()
        .find(|e| e.number == entity_num)
        .map_or(0, |e| e.e_flags)
}

/// [`BrassShot`] for `entity_num`'s shot using an explicit firing hand, event-time weapon, and
/// `eFlags` (#387, #399, #411). Returns `None` when `EF_ZOOMING` is set or the weapon ejects no
/// brass.
fn brass_shot_for_hand(
    ctx: &VfxRouteCtx<'_>,
    entity_num: i32,
    left_hand: bool,
    explicit_weapon: Option<i32>,
    explicit_e_flags: Option<i32>,
    explicit_mounted: bool,
) -> Option<BrassShot> {
    let base_e_flags = explicit_e_flags.unwrap_or_else(|| shooter_e_flags(ctx, entity_num));
    if base_e_flags & EF_ZOOMING != 0 {
        return None;
    }
    let hand = usize::from(left_hand);
    let in_water = |p: glam::Vec3| {
        ctx.clip.is_some_and(|c| {
            c.point_contents(p, 0) & (CONTENTS_WATER | etgold_physics::contents::CONTENTS_SLIME)
                != 0
        })
    };
    if let Some(fp) = ctx
        .anchors
        .and_then(|a| a.first_person_brass)
        .filter(|b| b.client == entity_num)
    {
        let e_flags = explicit_e_flags.unwrap_or(0) | fp.e_flags;
        if e_flags & EF_ZOOMING != 0 {
            return None;
        }
        let mut point = fp.points[hand];
        let mut axis = fp.axis;
        let mut velocity = fp.velocity;
        let mut origin = fp.origin;
        if entity_num == ctx.local.client_num && ctx.local.first_person {
            if let Some((prev_eye, prev_angles)) = ctx.local.prev_camera {
                let prev_axis = etgold_models::angles_to_axis(prev_angles);
                let cur_axis = etgold_models::angles_to_axis(ctx.local.view_angles);
                let local_offset = prev_axis.transpose() * (point - prev_eye);
                point = ctx.local.eye + cur_axis * local_offset;
                axis = cur_axis;
                velocity = ctx.local.velocity;
                origin = ctx.local.origin;
            } else if ctx.local.origin != fp.origin {
                point += ctx.local.origin - fp.origin;
                origin = ctx.local.origin;
                if ctx.local.velocity != glam::Vec3::ZERO {
                    velocity = ctx.local.velocity;
                }
            }
        }
        return Some(BrassShot {
            func: fp.func,
            weapon: explicit_weapon.unwrap_or(fp.weapon),
            e_flags,
            origin,
            axis,
            velocity,
            first_person: Some(point),
            third_person_offset: fp.third_person_offset,
            in_water: in_water(point),
        });
    }
    if let Some(tp) = ctx
        .anchors
        .and_then(|a| a.third_person_brass.get(&entity_num))
    {
        let (origin, angles, velocity, ent_e_flags) =
            match ctx.entities.iter().find(|e| e.number == entity_num) {
                Some(e) => (e.origin, e.angles, e.velocity, e.e_flags),
                None if entity_num == ctx.local.client_num => (
                    ctx.local.origin,
                    glam::Vec3::new(0.0, ctx.local.yaw, 0.0),
                    ctx.local.velocity,
                    0,
                ),
                None => return None,
            };
        let e_flags = explicit_e_flags.unwrap_or(ent_e_flags);
        if e_flags & EF_ZOOMING != 0 {
            return None;
        }
        let axis = etgold_models::angles_to_axis(angles);
        let offset = tp.offset;
        return Some(BrassShot {
            func: tp.func,
            weapon: explicit_weapon.unwrap_or(tp.weapon),
            e_flags,
            origin,
            axis,
            velocity,
            first_person: None,
            third_person_offset: offset,
            in_water: in_water(origin + axis * offset),
        });
    }
    // Stationary MG42, AA gun, and 3P mounted tank MGs hide handheld weapons (`held_weapon_hidden`
    // / `viewmodel_hidden`) yet still eject belt-fed machinegun brass (#399).
    let mounted_flags = EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK;
    if explicit_mounted || base_e_flags & mounted_flags != 0 {
        let (origin, angles, velocity, ent_e_flags) = if entity_num == ctx.local.client_num {
            (
                ctx.local.origin,
                ctx.local.view_angles,
                ctx.local.velocity,
                base_e_flags,
            )
        } else {
            let e = ctx.entities.iter().find(|e| e.number == entity_num)?;
            (e.origin, e.angles, e.velocity, e.e_flags)
        };
        let e_flags = if (base_e_flags | ent_e_flags) & mounted_flags != 0 {
            base_e_flags | ent_e_flags
        } else {
            base_e_flags | ent_e_flags | EF_MG42_ACTIVE
        };
        // `CG_MachineGunEjectBrass`: tank gunners eject from `tank->mountedMG42.origin`.
        let origin = match ctx.anchors.and_then(|a| a.mounted_guns.get(&entity_num)) {
            Some(gun) if e_flags & EF_MOUNTEDTANK != 0 => bevy_to_et_pos(*gun),
            _ => origin,
        };
        let axis = etgold_models::angles_to_axis(angles);
        return Some(BrassShot {
            func: EjectBrassFunc::MachineGun,
            weapon: explicit_weapon.unwrap_or(WeaponId::MobileMg42.as_i32()),
            e_flags,
            origin,
            axis,
            velocity,
            first_person: None,
            third_person_offset: glam::Vec3::ZERO,
            in_water: in_water(origin),
        });
    }
    None
}

/// [`BrassShot`] for `entity_num`'s shot from its held weapon's `.weap` (`None` when the
/// weapon ejects nothing, or its assets / entity are unknown).
fn brass_shot(ctx: &VfxRouteCtx<'_>, entity_num: i32) -> Option<BrassShot> {
    let left_hand = ctx.anchors.is_some_and(|a| a.akimbo_fire(entity_num));
    brass_shot_for_hand(ctx, entity_num, left_hand, None, None, false)
}

/// Resolves the shooter entity for a fire / overheat event at `origin`: prefers the paired
/// `EV_FIRE_WEAPON` audio event, falling back to matching `origin` against the local predicted
/// player and interpolated entities so silent tools (`WP_PLIERS`, `WP_MEDIC_SYRINGE`) are still
/// identified.
fn resolve_flash_shooter(
    out: &CGameOutput,
    ctx: &VfxRouteCtx<'_>,
    origin: glam::Vec3,
) -> Option<i32> {
    if let Some(n) = crate::render::weapons::muzzle_flash_shooter(out, origin) {
        return Some(n);
    }
    if ctx.local.origin.distance_squared(origin) < 4.0 {
        return Some(ctx.local.client_num);
    }
    ctx.entities
        .iter()
        .find(|e| e.origin.distance_squared(origin) < 4.0)
        .map(|e| e.number)
}

/// Live Bevy-space muzzle `(pos, dir)` for `shooter` and an explicit firing hand: for the local
/// player in first person, re-projects the viewmodel `tag_flash` onto this frame's live predicted
/// camera (or uses the camera-relative fallback) so firing VFX never lag sideways while strafing.
fn resolve_muzzle_pose_for_hand(
    ctx: &VfxRouteCtx<'_>,
    shooter: i32,
    left_hand: bool,
) -> Option<(Vec3, Vec3)> {
    if shooter == ctx.local.client_num && ctx.local.first_person {
        if let Some((pos, dir)) = ctx
            .anchors
            .and_then(|a| a.anchor_for_hand(shooter, left_hand))
        {
            return Some(match ctx.local.prev_camera {
                Some((prev_eye, prev_angles)) => reproject_local_pose(
                    pos,
                    dir,
                    prev_eye,
                    prev_angles,
                    ctx.local.eye,
                    ctx.local.view_angles,
                ),
                None => (pos, dir),
            });
        }
        return Some(fallback_local_muzzle_pose(
            ctx.local.eye,
            ctx.local.view_angles,
        ));
    }
    ctx.anchors
        .and_then(|a| a.anchor_for_hand(shooter, left_hand))
}

/// Live Bevy-space muzzle `(pos, dir)` for `shooter` using the last recorded hand.
fn resolve_muzzle_pose(ctx: &VfxRouteCtx<'_>, shooter: i32) -> Option<(Vec3, Vec3)> {
    let left_hand = ctx.anchors.is_some_and(|a| a.akimbo_fire(shooter));
    resolve_muzzle_pose_for_hand(ctx, shooter, left_hand)
}

/// Contact point and outward surface normal (Bevy space) for subtle `WP_PLIERS` repair sparks.
fn tool_spark_pose(
    ctx: &VfxRouteCtx<'_>,
    shooter: Option<i32>,
    fallback_origin_et: glam::Vec3,
) -> (Vec3, Vec3) {
    let (start_et, dir_et) = if shooter == Some(ctx.local.client_num) {
        let axis = etgold_models::angles_to_axis(ctx.local.view_angles);
        (ctx.local.eye, axis.x_axis)
    } else if let Some(ent) = shooter.and_then(|n| ctx.entities.iter().find(|e| e.number == n)) {
        let axis = etgold_models::angles_to_axis(ent.angles);
        (ent.origin + glam::Vec3::Z * 26.0, axis.x_axis)
    } else {
        (fallback_origin_et + glam::Vec3::Z * 26.0, glam::Vec3::X)
    };
    if let Some(clip) = ctx.clip {
        let tr = clip.box_trace(
            start_et,
            start_et + dir_et * 64.0,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SHOT,
        );
        if tr.fraction < 1.0 && !tr.start_solid {
            return (et_pos_to_bevy(tr.end_pos), et_dir_to_bevy(tr.plane_normal));
        }
    }
    // Non-BSP interactable entities (dynamite, landmines, script_mover vehicles/tanks) live in
    // `ctx.entities` rather than world model 0: snap sparks onto the closest entity along the ray.
    if let Some(target_et) = ctx
        .entities
        .iter()
        .filter(|e| Some(e.number) != shooter)
        .filter_map(|e| {
            let delta = e.origin - start_et;
            let along = delta.dot(dir_et);
            if !(4.0..=72.0).contains(&along) {
                return None;
            }
            let perp_sq = (delta - dir_et * along).length_squared();
            (perp_sq <= 28.0 * 28.0).then_some((along, e.origin))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, pos)| pos)
    {
        return (
            et_pos_to_bevy(target_et),
            et_dir_to_bevy(-dir_et).normalize_or(Vec3::Y),
        );
    }
    let tip_et = start_et + dir_et * 28.0 - glam::Vec3::Z * 4.0;
    (
        et_pos_to_bevy(tip_et),
        et_dir_to_bevy(-dir_et).normalize_or(Vec3::Y),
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
        style: SplashStyle::Ring,
        delay_sec: 0.0,
    }
}

/// `playerMins[2]`: the feet sit this far below a player's origin.
const PLAYER_FEET_Z: f32 = -24.0;
/// `playerMaxs[2]`: the top of a standing player's hull above its origin.
const PLAYER_HEAD_Z: f32 = 48.0;
/// Typical eye height above a player's origin (between standing and crouched `viewheight`).
const PLAYER_EYE_Z: f32 = 32.0;
/// `CGameVfxEvent::scale` below this on `VfxKind::WaterEnter` / `WaterExit` is the head crossing
/// the surface (`0.5`) rather than the feet (`1.0`).
const WATER_HEAD_EVENT_SCALE_MAX: f32 = 0.75;
/// Speed (units / second) at which a body hits the water with intensity `1.0`: about a running
/// jump.
const SPLASH_REFERENCE_SPEED: f32 = 420.0;

/// First water surface (Z-up) met going straight down from `top` to `bottom`; `None` when
/// `top` is already under water or the column is dry. Lava and slime do not count: they get no
/// white-water splash.
fn water_surface_in_column(
    clip: &ClipMap,
    top: glam::Vec3,
    bottom: glam::Vec3,
) -> Option<glam::Vec3> {
    let tr = clip.box_trace(
        top,
        bottom,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        CONTENTS_WATER,
    );
    (!tr.start_solid && tr.fraction < 1.0).then_some(tr.end_pos)
}

/// Water surface (Z-up) that a player at `origin` moving at `velocity` is breaking: the one
/// crossing their hull or, for a player who just stepped or jumped clear of the water, the one
/// they left behind (a short way back along their travel, or below their feet). `None` when the
/// player is completely under water or nowhere near any.
#[must_use]
pub fn player_water_surface(
    clip: &ClipMap,
    origin: glam::Vec3,
    velocity: glam::Vec3,
) -> Option<glam::Vec3> {
    let top = glam::Vec3::Z * (PLAYER_HEAD_Z + 8.0);
    let feet = glam::Vec3::Z * (PLAYER_FEET_Z - 16.0);
    if clip.point_contents(origin + top, 0) & CONTENTS_WATER != 0 {
        return None;
    }
    if let Some(surface) = water_surface_in_column(clip, origin + top, origin + feet) {
        return Some(surface);
    }
    // Walked up out of the shallows: the waterline is just behind.
    let back = glam::Vec3::new(velocity.x, velocity.y, 0.0).normalize_or_zero() * 28.0;
    if back != glam::Vec3::ZERO
        && let Some(surface) =
            water_surface_in_column(clip, origin - back + top, origin - back + feet)
    {
        return Some(surface);
    }
    // Jumped clear: the water is still below.
    water_surface_in_column(
        clip,
        origin + feet,
        origin + glam::Vec3::Z * (PLAYER_FEET_Z - 72.0),
    )
}

/// How hard a body moving at `velocity` (Z-up, units / second) breaks the surface on the way
/// in: `0.25` for wading in, about `1.0` for a running jump, up to `2.0` for a long fall.
/// Falling counts in full; running in only glances the surface.
#[must_use]
pub fn water_entry_intensity(velocity: glam::Vec3) -> f32 {
    if !velocity.is_finite() {
        return 0.25;
    }
    let falling = (-velocity.z).max(0.0);
    let running = velocity.truncate().length();
    ((falling + 0.45 * running) / SPLASH_REFERENCE_SPEED).clamp(0.25, 2.0)
}

/// How much water a body moving at `velocity` (Z-up, units / second) drags up on the way out:
/// `0.2` for walking out of the shallows up to `1.2` for leaping clear.
#[must_use]
pub fn water_exit_intensity(velocity: glam::Vec3) -> f32 {
    if !velocity.is_finite() {
        return 0.2;
    }
    let rising = velocity.z.max(0.0);
    let running = velocity.truncate().length();
    ((rising + 0.6 * running) / SPLASH_REFERENCE_SPEED).clamp(0.2, 1.2)
}

/// The player at `origin` (the local one or the nearest player entity, within 64 units):
/// `(entity number, velocity, is the local player)`.
fn player_at(ctx: &VfxRouteCtx<'_>, origin: glam::Vec3) -> Option<(i32, glam::Vec3, bool)> {
    const ET_PLAYER: i32 = 1;
    let mut best = (
        ctx.local.origin.distance_squared(origin),
        ctx.local.client_num,
        ctx.local.velocity,
        true,
    );
    for e in ctx.entities.iter().filter(|e| e.e_type == ET_PLAYER) {
        let d = e.origin.distance_squared(origin);
        if d < best.0 {
            best = (d, e.number, e.velocity, false);
        }
    }
    (best.0 < 64.0 * 64.0).then_some((best.1, best.2, best.3))
}

/// A soft ripple train or foam patch on the water at `surface` (Z-up).
fn surface_ripples(
    surface: glam::Vec3,
    style: SplashStyle,
    radius: f32,
    duration_sec: f32,
    alpha: f32,
    delay_sec: f32,
) -> WaterSplashEvent {
    WaterSplashEvent {
        pos: et_pos_to_bevy(surface),
        normal: Vec3::Y,
        radius,
        duration_sec,
        color: [0.9, 0.95, 1.0, alpha],
        style,
        delay_sec,
    }
}

/// Routes a player's body breaking a water surface (`VfxKind::WaterEnter` / `WaterExit`,
/// `exit` for the latter): spray sized by how fast the body is moving, ripple trains and a foam
/// patch spreading on the surface, and water running off the body once it is out.
///
/// The first-person viewer never gets particles on top of the camera: no centre jet when their
/// feet go in, nothing at all at eye level when their head crosses the surface, and no drips
/// off a body they cannot see.
fn route_water_transition(
    routed: &mut RoutedVfx,
    ctx: &VfxRouteCtx<'_>,
    ev: &etgold_cgame::CGameVfxEvent,
    exit: bool,
) {
    let head = ev.scale < WATER_HEAD_EVENT_SCALE_MAX;
    let player = player_at(ctx, ev.origin);
    let velocity = player.map_or(glam::Vec3::ZERO, |(_, v, _)| v);
    let own_view = player.is_some_and(|(_, _, local)| local) && ctx.local.first_person;
    let mut k = if exit {
        water_exit_intensity(velocity)
    } else {
        water_entry_intensity(velocity)
    };
    if head {
        // The feet already broke the surface; the head only disturbs it again.
        k *= 0.55;
    }

    let surface = match ctx.clip {
        Some(clip) => player_water_surface(clip, ev.origin, velocity),
        // No collision map: assume the surface is level with whatever just crossed it.
        None => Some(ev.origin + glam::Vec3::Z * if head { PLAYER_EYE_Z } else { PLAYER_FEET_Z }),
    };
    // No water surface in reach (deep under water, or the liquid is lava / slime): nothing to
    // splash.
    let Some(surface) = surface else {
        return;
    };
    if !(head && own_view) {
        routed.vfx.push(SpawnVfxEvent::WaterSplash {
            pos: et_pos_to_bevy(surface),
            vel: et_dir_to_bevy(velocity),
            intensity: k,
            exit,
            around_viewer: own_view,
        });
    }
    // Leaving drags less water about than plunging in, and the head less than the body.
    let reach = if exit { 0.7 } else { 1.0 } * if head { 0.7 } else { 1.0 };
    let radius = (34.0 + 46.0 * k) * reach;
    let duration = 1.3 + 0.7 * k;
    let ripples = |radius: f32, alpha: f32, delay: f32| {
        surface_ripples(
            surface,
            SplashStyle::Ripples,
            radius,
            duration,
            alpha,
            delay,
        )
    };
    routed.splashes.push(surface_ripples(
        surface,
        SplashStyle::Foam,
        (14.0 + 16.0 * k) * reach,
        0.9 + 0.5 * k,
        (0.26 + 0.14 * k).min(0.5) * reach,
        0.0,
    ));
    routed.splashes.push(ripples(radius, 0.45 * reach, 0.0));
    routed
        .splashes
        .push(ripples(radius * 0.8, 0.3 * reach, 0.28));
    if !exit && !head && k >= 0.9 {
        routed.splashes.push(ripples(radius * 0.65, 0.2, 0.6));
    }

    // Water keeps running off a body for a moment after it comes out.
    if exit
        && !own_view
        && let Some((entity_num, ..)) = player
    {
        let (height, duration_sec, rate) = if head {
            (PLAYER_EYE_Z - 2.0, 0.9, 16.0)
        } else {
            (4.0, 1.4 + 0.6 * k, 22.0 + 14.0 * k)
        };
        routed.vfx.push(SpawnVfxEvent::WaterDrips {
            pos: et_pos_to_bevy(ev.origin),
            vel: et_dir_to_bevy(velocity),
            follow: Some(entity_num),
            offset: Vec3::Y * height,
            duration_sec,
            rate,
        });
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
                if shooter == ctx.local.client_num
                    && is_pliers_interaction_hint(ctx.local.server_cursor_hint)
                {
                    let (spark_pos, spark_normal) =
                        tool_spark_pose(ctx, Some(shooter), shot.origin);
                    routed.vfx.push(SpawnVfxEvent::ToolSparks {
                        pos: spark_pos,
                        normal: spark_normal,
                    });
                }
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
                    routed.vfx.push(SpawnVfxEvent::ShellCasing {
                        pos: et_pos_to_bevy(brass.pos),
                        vel: et_dir_to_bevy(brass.vel),
                        model: brass.model,
                    });
                } else if shot.mounted || shot.weapon.def().clip_size > 1 {
                    let roll = next_roll(rng);
                    let carrier_vel = if shooter == ctx.local.client_num {
                        et_dir_to_bevy(ctx.local.velocity)
                    } else {
                        Vec3::ZERO
                    };
                    let casing = match resolve_muzzle_pose_for_hand(ctx, shooter, left_hand) {
                        Some((muzzle, forward)) => {
                            let forward = forward.normalize_or(Vec3::Z);
                            let right = forward.cross(Vec3::Y).normalize_or(Vec3::X);
                            SpawnVfxEvent::ShellCasing {
                                pos: muzzle - forward * 12.0 + right * 2.0,
                                vel: right * (55.0 + roll * 50.0) + Vec3::Y * (95.0 + roll * 60.0)
                                    - forward * 10.0
                                    + carrier_vel,
                                model: BrassModel::SmallGun,
                            }
                        }
                        None => SpawnVfxEvent::ShellCasing {
                            pos: et_pos_to_bevy(shot.origin) + Vec3::Y * 16.0,
                            vel: Vec3::new(0.0, 110.0 + roll * 40.0, 0.0) + carrier_vel,
                            model: BrassModel::SmallGun,
                        },
                    };
                    routed.vfx.push(casing);
                }
            }
        }
        let (pos, dir) = resolve_muzzle_pose_for_hand(ctx, shooter, left_hand)
            .unwrap_or_else(|| (et_pos_to_bevy(shot.origin), et_dir_to_bevy(glam::Vec3::X)));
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
        if has_explicit_shots {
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
        let pos = et_pos_to_bevy(ev.origin);
        let dir = et_dir_to_bevy(ev.direction_or_end);
        let spawn = match ev.kind {
            VfxKind::MuzzleFlash | VfxKind::FlameStream => {
                // Legacy fallback when `out.shots` is absent (synthetic tests or map flame traps).
                let shooter = resolve_flash_shooter(out, ctx, ev.origin);
                if shooter.is_some_and(|n| shooter_e_flags(ctx, n) & EF_ZOOMING != 0) {
                    continue;
                }
                let weapon_id = shooter.map_or(0, |n| shooter_weapon(ctx, n));
                if ev.kind == VfxKind::MuzzleFlash {
                    if weapon_id == WP_PLIERS {
                        // Only spark while actively interacting with a buildable, repairable,
                        // dynamite, or landmine target (`server_cursor_hint`), never in mid-air.
                        if shooter == Some(ctx.local.client_num)
                            && is_pliers_interaction_hint(ctx.local.server_cursor_hint)
                        {
                            let (spark_pos, spark_normal) =
                                tool_spark_pose(ctx, shooter, ev.origin);
                            routed.vfx.push(SpawnVfxEvent::ToolSparks {
                                pos: spark_pos,
                                normal: spark_normal,
                            });
                        }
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
                    routed.vfx.push(SpawnVfxEvent::ShellCasing {
                        pos: et_pos_to_bevy(brass.pos),
                        vel: et_dir_to_bevy(brass.vel),
                        model: brass.model,
                    });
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
                let start = if ev.kind == VfxKind::BulletTracer {
                    let local_shot = ctx.local.first_person
                        && (ev.origin.distance_squared(ctx.local.origin)
                            < TRACER_TAG_SNAP * TRACER_TAG_SNAP
                            || ev.origin.distance_squared(ctx.local.eye)
                                < TRACER_TAG_SNAP * TRACER_TAG_SNAP);
                    if local_shot
                        && let Some((muzzle, _)) = resolve_muzzle_pose(ctx, ctx.local.client_num)
                    {
                        muzzle
                    } else {
                        snap_to_muzzle(ctx.anchors, pos)
                    }
                } else {
                    pos
                };
                SpawnVfxEvent::Tracer {
                    start,
                    end: et_pos_to_bevy(ev.direction_or_end),
                    color: Color::srgba(1.0, 0.9, 0.6, 0.8),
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
                    (et_pos_to_bevy(h.pos), et_dir_to_bevy(h.normal))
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
                // `PS_FX_WATER`: blasts in water throw a big splash too.
                if clip.is_some_and(|c| c.point_contents(ev.origin, 0) & CONTENTS_WATER != 0) {
                    routed.splashes.push(splash(ev.origin, radius * 0.5, 0.9));
                }
                SpawnVfxEvent::Explosion { pos, radius, kind }
            }
            VfxKind::SmokePlume => {
                // A puff paired with its shooter's sound (`EV_WEAP_OVERHEAT`) rises from the
                // overheated barrel's `tag_flash` and lingers ~3 s.
                let muzzle = resolve_flash_shooter(out, ctx, ev.origin)
                    .and_then(|n| resolve_muzzle_pose(ctx, n));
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
                let carrier_vel = if shooter == Some(ctx.local.client_num) {
                    et_dir_to_bevy(ctx.local.velocity)
                } else {
                    Vec3::ZERO
                };
                match shooter.and_then(|n| resolve_muzzle_pose(ctx, n)) {
                    Some((muzzle, forward)) => {
                        let forward = forward.normalize_or(Vec3::Z);
                        let right = forward.cross(Vec3::Y).normalize_or(Vec3::X);
                        SpawnVfxEvent::ShellCasing {
                            pos: muzzle - forward * 12.0 + right * 2.0,
                            vel: right * (55.0 + roll * 50.0) + Vec3::Y * (95.0 + roll * 60.0)
                                - forward * 10.0
                                + carrier_vel,
                            model: BrassModel::SmallGun,
                        }
                    }
                    None => SpawnVfxEvent::ShellCasing {
                        pos: pos + Vec3::Y * 16.0,
                        vel: Vec3::new(0.0, 110.0 + roll * 40.0, 0.0) + dir * 60.0 + carrier_vel,
                        model: BrassModel::SmallGun,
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
                    style: SplashStyle::Ring,
                    delay_sec: 0.0,
                });
                continue;
            }
            VfxKind::WaterEnter | VfxKind::WaterExit => {
                route_water_transition(&mut routed, ctx, ev, ev.kind == VfxKind::WaterExit);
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

    fn test_entity(
        number: i32,
        origin: glam::Vec3,
        state: etgold_net::EntityState,
    ) -> InterpolatedEntity {
        InterpolatedEntity {
            number,
            e_type: 1,
            e_flags: 0,
            origin,
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: number,
            team_num: 0,
            teleported: false,
            state,
        }
    }

    fn brass_shot(func: EjectBrassFunc, weapon: i32) -> BrassShot {
        BrassShot {
            func,
            weapon,
            e_flags: 0,
            origin: glam::Vec3::new(100.0, 0.0, 0.0),
            // Facing +Y: forward +Y, left -X, up +Z.
            axis: etgold_models::angles_to_axis(glam::Vec3::new(0.0, 90.0, 0.0)),
            velocity: glam::Vec3::new(0.0, 0.0, 10.0),
            first_person: None,
            third_person_offset: glam::Vec3::ZERO,
            in_water: false,
        }
    }

    #[test]
    fn brass_ejects_like_cg_machine_gun_eject_brass() {
        // `crandom() == 0` / `random() == 0.5`: velocity (-50, -100, 225) in view axes, i.e.
        // backwards and to the right (+X when facing +Y), plus the player's velocity.
        let shot = brass_shot(EjectBrassFunc::MachineGun, 8);
        let b = eject_brass(&shot, || 0.5);
        assert_eq!(b.model, BrassModel::SmallGun, "Thompson: small-gun brass");
        assert_eq!(
            b.pos, shot.origin,
            "no thirdPerson.ejectBrassOffset: the body origin"
        );
        assert!(
            (b.vel - glam::Vec3::new(100.0, -50.0, 235.0)).length() < 1e-3,
            "{}",
            b.vel
        );
        // Rifles and MGs throw the long shell; first person leaves from `tag_brass`.
        let fp = BrassShot {
            first_person: Some(glam::Vec3::new(1.0, 2.0, 3.0)),
            ..brass_shot(EjectBrassFunc::MachineGun, 30)
        };
        let b = eject_brass(&fp, || 0.5);
        assert_eq!(b.model, BrassModel::MachineGun, "mobile MG42");
        assert_eq!(b.pos, glam::Vec3::new(1.0, 2.0, 3.0));
        // Third-person offsets are along the shooter's axes (forward, left, up).
        let offset = BrassShot {
            third_person_offset: glam::Vec3::new(10.0, 0.0, 5.0),
            ..shot
        };
        let b = eject_brass(&offset, || 0.5);
        assert!((b.pos - glam::Vec3::new(100.0, 10.0, 5.0)).length() < 1e-4);
        // Under water the casing barely moves (`waterScale 0.1`).
        let wet = BrassShot {
            in_water: true,
            ..shot
        };
        let b = eject_brass(&wet, || 0.5);
        assert!((b.vel - glam::Vec3::new(10.0, -5.0, 32.5)).length() < 1e-3);
        // Mounted MG42: belt-fed rounds from the breech offset.
        let mounted = BrassShot {
            e_flags: EF_MG42_ACTIVE,
            ..shot
        };
        let b = eject_brass(&mounted, || 0.5);
        assert_eq!(b.model, BrassModel::MachineGun);
        assert!((b.pos - glam::Vec3::new(104.0, 25.0, 28.0)).length() < 1e-3);
        // `CG_PanzerFaustEjectBrass`: the tube flies right at 200 u/s.
        let pf = eject_brass(&brass_shot(EjectBrassFunc::PanzerFaust, 5), || 0.5);
        assert_eq!(pf.model, BrassModel::Panzerfaust);
        assert!((pf.vel - glam::Vec3::new(200.0, 16.0, 10.0)).length() < 1e-3);
        assert_eq!(BrassModel::Panzerfaust.size_scale(), 2.5);
        assert_eq!(BrassModel::Panzerfaust.lifetime_secs(2.5, 0.0), 20.0);
        assert_eq!(BrassModel::SmallGun.lifetime_secs(2.0, 1.0), 2.5);
    }

    #[test]
    fn known_weap_brass_rides_the_shot_and_replaces_the_cgame_guess() {
        use crate::render::weapons::{FirstPersonBrass, ThirdPersonBrass};
        let origin = glam::Vec3::new(1.0, 2.0, 3.0);
        let mut out = CGameOutput::new();
        out.audio.push(etgold_cgame::CGameAudioEvent::Spatial {
            sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
            origin,
            entity_num: Some(4),
            volume: 1.0,
            max_distance: 2048.0,
        });
        for kind in [VfxKind::MuzzleFlash, VfxKind::BrassEject] {
            out.vfx.push(CGameVfxEvent {
                origin,
                ..vfx(kind, 1.0, [1.0; 4])
            });
        }
        let ent = test_entity(
            4,
            glam::Vec3::new(50.0, 0.0, 0.0),
            etgold_net::EntityState::default(),
        );
        let mut anchors = MuzzleAnchors::default();
        anchors.third_person_brass.insert(
            4,
            ThirdPersonBrass {
                func: EjectBrassFunc::MachineGun,
                weapon: 3,
                offset: glam::Vec3::ZERO,
            },
        );
        let body = ent.origin;
        let entities = [ent];
        let route = |anchors: &MuzzleAnchors| {
            let ctx = VfxRouteCtx {
                anchors: Some(anchors),
                entities: &entities,
                ..ctx()
            };
            route_cgame_vfx(&out, &ctx, &mut 1)
                .vfx
                .into_iter()
                .filter_map(|v| match v {
                    SpawnVfxEvent::ShellCasing { pos, .. } => Some(pos),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        // Exactly one casing, from the shooter's body (not the cgame's breech guess).
        assert_eq!(route(&anchors), [et_pos_to_bevy(body)]);
        // First person: from the firing hand's `tag_brass` (`EV_FIRE_WEAPONB` -> slot 1).
        anchors.first_person_brass = Some(FirstPersonBrass {
            client: 4,
            func: EjectBrassFunc::MachineGun,
            weapon: 36,
            e_flags: 0,
            points: [glam::Vec3::splat(7.0), glam::Vec3::splat(9.0)],
            axis: glam::Mat3::IDENTITY,
            velocity: glam::Vec3::ZERO,
            origin: glam::Vec3::ZERO,
            third_person_offset: glam::Vec3::ZERO,
        });
        assert_eq!(route(&anchors), [et_pos_to_bevy(glam::Vec3::splat(7.0))]);
        anchors.akimbo_fire.insert(4, true);
        assert_eq!(route(&anchors), [et_pos_to_bevy(glam::Vec3::splat(9.0))]);
        // A weapon without `ejectBrassFunc` (unknown `.weap`): the cgame's brass event.
        assert_eq!(route(&MuzzleAnchors::default()).len(), 1);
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

    #[test]
    fn pliers_and_non_firearm_tools_suppress_muzzle_flash_and_emit_tool_sparks() {
        let origin = glam::Vec3::new(100.0, 50.0, 24.0);
        let mut out = CGameOutput::new();
        // Pliers emit no fire sound in stock weapon defs; origin matching still identifies local.
        out.vfx.push(CGameVfxEvent {
            origin,
            ..vfx(VfxKind::MuzzleFlash, 1.0, [1.0, 0.82, 0.45, 1.0])
        });

        let mut c = ctx();
        c.local = LocalShooter {
            client_num: 2,
            weapon: i32::from(WP_PLIERS),
            origin,
            eye: origin + glam::Vec3::Z * 26.0,
            view_angles: glam::Vec3::new(0.0, 90.0, 0.0),
            server_cursor_hint: 0,
            ..LocalShooter::default()
        };
        // Waving pliers in thin air or at non-pliers hints (e.g. HINT_DOOR = 4) must not spark.
        for idle_hint in [0, 3, 4, 13, 16, 45, 50] {
            c.local.server_cursor_hint = idle_hint;
            let routed = route_cgame_vfx(&out, &c, &mut 1);
            assert!(
                routed.vfx.is_empty(),
                "WP_PLIERS with non-interaction hint {idle_hint} must emit no sparks, got {:?}",
                routed.vfx
            );
        }

        // Actively interacting with a constructible/repair/dynamite/disarm/landmine target sparks.
        for active_hint in [38, 39, 41, 42, 44] {
            c.local.server_cursor_hint = active_hint;
            let routed = route_cgame_vfx(&out, &c, &mut 1);
            assert_eq!(routed.vfx.len(), 1);
            assert!(
                matches!(routed.vfx[0], SpawnVfxEvent::ToolSparks { .. }),
                "WP_PLIERS with active hint {active_hint} must route to subtle ToolSparks, got {:?}",
                routed.vfx
            );
        }

        // Other non-firearm tools (knife, syringe, binoculars, medkit, ammo, smoke) emit no flash.
        for tool in [1, 11, 12, 19, 20, 22, 29, 44, 48] {
            c.local.weapon = tool;
            let routed = route_cgame_vfx(&out, &c, &mut 1);
            assert!(
                routed.vfx.is_empty(),
                "non-firearm weapon {tool} must emit no gunfire flash, got {:?}",
                routed.vfx
            );
        }

        // Real firearms (MP40 = 3) still emit a MuzzleFlash.
        c.local.weapon = 3;
        let routed = route_cgame_vfx(&out, &c, &mut 1);
        assert!(matches!(
            routed.vfx.as_slice(),
            [SpawnVfxEvent::MuzzleFlash {
                weapon_id: 3,
                follow_local_muzzle: true,
                ..
            }]
        ));
    }

    #[test]
    fn local_first_person_firing_vfx_reprojects_to_live_camera_while_strafing() {
        use crate::render::weapons::FirstPersonBrass;

        let prev_eye = glam::Vec3::new(0.0, 0.0, 50.0);
        let strafe_delta_et = glam::Vec3::new(14.0, 0.0, 0.0);
        let cur_eye = prev_eye + strafe_delta_et;
        let angles = glam::Vec3::new(0.0, 90.0, 0.0); // Facing North (+Y ET / -Z Bevy)

        let prev_muzzle_bevy = et_pos_to_bevy(prev_eye + glam::Vec3::new(4.0, 22.0, -3.0));
        let prev_brass_et = prev_eye + glam::Vec3::new(6.0, 12.0, -4.0);
        let anchors = MuzzleAnchors {
            first_person: Some((1, prev_muzzle_bevy, Vec3::NEG_Z)),
            first_person_brass: Some(FirstPersonBrass {
                client: 1,
                func: EjectBrassFunc::MachineGun,
                weapon: 3,
                e_flags: 0,
                points: [prev_brass_et, prev_brass_et],
                axis: etgold_models::angles_to_axis(angles),
                velocity: glam::Vec3::ZERO,
                origin: glam::Vec3::ZERO,
                third_person_offset: glam::Vec3::ZERO,
            }),
            ..MuzzleAnchors::default()
        };

        let lagged_snapshot_origin = glam::Vec3::new(-40.0, 0.0, 24.0);
        let mut out = CGameOutput::new();
        out.audio.push(etgold_cgame::CGameAudioEvent::Spatial {
            sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
            origin: lagged_snapshot_origin,
            entity_num: Some(1),
            volume: 1.0,
            max_distance: 1250.0,
        });
        out.vfx.push(CGameVfxEvent {
            origin: lagged_snapshot_origin,
            ..vfx(VfxKind::MuzzleFlash, 1.0, [1.0, 0.82, 0.45, 1.0])
        });
        out.vfx.push(CGameVfxEvent {
            origin: lagged_snapshot_origin,
            ..vfx(VfxKind::SmokePlume, 0.4, [0.85, 0.85, 0.85, 0.65])
        });

        let route_ctx = VfxRouteCtx {
            anchors: Some(&anchors),
            local: LocalShooter {
                client_num: 1,
                weapon: 3,
                origin: cur_eye - glam::Vec3::Z * 26.0,
                eye: cur_eye,
                view_angles: angles,
                velocity: glam::Vec3::new(320.0, 0.0, 0.0),
                yaw: 90.0,
                first_person: true,
                prev_camera: Some((prev_eye, angles)),
                server_cursor_hint: 0,
            },
            ..ctx()
        };
        let routed = route_cgame_vfx(&out, &route_ctx, &mut 1);
        let expected_muzzle = prev_muzzle_bevy + et_pos_to_bevy(strafe_delta_et);
        let expected_brass = et_pos_to_bevy(prev_brass_et + strafe_delta_et);

        let flash = routed
            .vfx
            .iter()
            .find_map(|v| match v {
                SpawnVfxEvent::MuzzleFlash {
                    pos,
                    follow_local_muzzle,
                    ..
                } => Some((*pos, *follow_local_muzzle)),
                _ => None,
            })
            .expect("local muzzle flash");
        assert!(
            (flash.0 - expected_muzzle).length() < 1e-3,
            "flash must re-project to live strafed muzzle: got {}, want {expected_muzzle}",
            flash.0
        );
        assert!(flash.1, "local first-person flash must follow live muzzle");

        let brass_pos = routed
            .vfx
            .iter()
            .find_map(|v| match v {
                SpawnVfxEvent::ShellCasing { pos, .. } => Some(*pos),
                _ => None,
            })
            .expect("local shell casing");
        assert!(
            (brass_pos - expected_brass).length() < 1e-3,
            "brass must re-project to live strafed breech: got {brass_pos}, want {expected_brass}"
        );

        let smoke_pos = routed
            .vfx
            .iter()
            .find_map(|v| match v {
                SpawnVfxEvent::SmokePuff { pos, .. } => Some(*pos),
                _ => None,
            })
            .expect("local barrel smoke");
        assert!(
            (smoke_pos - expected_muzzle).length() < 1e-3,
            "barrel smoke must start at live strafed muzzle"
        );
    }

    #[test]
    fn explicit_shots_route_overlapping_silent_akimbo_mounted_and_zoomed_shots() {
        use crate::render::weapons::FirstPersonBrass;
        use etgold_cgame::CGameShotEvent;

        let shared_origin = glam::Vec3::new(100.0, 200.0, 24.0);
        let mut anchors = MuzzleAnchors::default();
        anchors
            .entities
            .insert(4, (Vec3::new(10.0, 2.0, 3.0), Vec3::X));
        anchors
            .entities
            .insert(5, (Vec3::new(20.0, 2.0, 3.0), Vec3::Z));
        anchors.first_person = Some((1, Vec3::new(1.0, 2.0, 3.0), Vec3::NEG_Z));
        anchors.first_person_b = Some((Vec3::new(-1.0, 2.0, 3.0), Vec3::NEG_Z));
        anchors.first_person_brass = Some(FirstPersonBrass {
            client: 1,
            func: EjectBrassFunc::MachineGun,
            weapon: WeaponId::AkimboColt.as_i32(),
            e_flags: 0,
            points: [
                glam::Vec3::new(5.0, 0.0, 0.0),
                glam::Vec3::new(-5.0, 0.0, 0.0),
            ],
            axis: glam::Mat3::IDENTITY,
            velocity: glam::Vec3::ZERO,
            origin: shared_origin,
            third_person_offset: glam::Vec3::ZERO,
        });

        // #387: overlapping shooters at the same origin + consecutive akimbo hands in one frame.
        let mut out = CGameOutput::new();
        out.shots.push(CGameShotEvent {
            shooter_entity_num: 4,
            weapon: WeaponId::Mp40,
            hand: ShotHand::Main,
            e_flags: 0,
            origin: shared_origin,
            last_shot: false,
            mounted: false,
        });
        out.shots.push(CGameShotEvent {
            shooter_entity_num: 5,
            weapon: WeaponId::Kar98,
            hand: ShotHand::Main,
            e_flags: 0,
            origin: shared_origin,
            last_shot: false,
            mounted: false,
        });
        // Consecutive right + left akimbo shots for local player 1 even after `local.weapon`
        // switched to Luger (batched weapon switch).
        out.shots.push(CGameShotEvent {
            shooter_entity_num: 1,
            weapon: WeaponId::AkimboColt,
            hand: ShotHand::Main,
            e_flags: 0,
            origin: shared_origin,
            last_shot: false,
            mounted: false,
        });
        out.shots.push(CGameShotEvent {
            shooter_entity_num: 1,
            weapon: WeaponId::AkimboColt,
            hand: ShotHand::AkimboLeft,
            e_flags: 0,
            origin: shared_origin,
            last_shot: false,
            mounted: false,
        });

        let mut c = ctx();
        c.anchors = Some(&anchors);
        c.local = LocalShooter {
            client_num: 1,
            weapon: WeaponId::Luger.as_i32(), // switched after the shots
            origin: shared_origin,
            first_person: true,
            ..LocalShooter::default()
        };
        let routed = route_cgame_vfx(&out, &c, &mut 1);
        let flashes: Vec<(Vec3, u16)> = routed
            .vfx
            .iter()
            .filter_map(|v| match v {
                SpawnVfxEvent::MuzzleFlash { pos, weapon_id, .. } => Some((*pos, *weapon_id)),
                _ => None,
            })
            .collect();
        assert_eq!(
            flashes,
            vec![
                (Vec3::new(10.0, 2.0, 3.0), WeaponId::Mp40.as_i32() as u16),
                (Vec3::new(20.0, 2.0, 3.0), WeaponId::Kar98.as_i32() as u16),
                (
                    Vec3::new(1.0, 2.0, 3.0),
                    WeaponId::AkimboColt.as_i32() as u16
                ),
                (
                    Vec3::new(-1.0, 2.0, 3.0),
                    WeaponId::AkimboColt.as_i32() as u16
                ),
            ]
        );
        let local_brass: Vec<Vec3> = routed
            .vfx
            .iter()
            .filter_map(|v| match v {
                SpawnVfxEvent::ShellCasing { pos, .. } => Some(*pos),
                _ => None,
            })
            .collect();
        assert!(local_brass.contains(&et_pos_to_bevy(glam::Vec3::new(5.0, 0.0, 0.0))));
        assert!(local_brass.contains(&et_pos_to_bevy(glam::Vec3::new(-5.0, 0.0, 0.0))));

        // #411: `EF_ZOOMING` suppresses BOTH muzzle flash and brass ejection in routing.rs.
        let mut zoomed_out = CGameOutput::new();
        zoomed_out.shots.push(CGameShotEvent {
            shooter_entity_num: 1,
            weapon: WeaponId::Mp40,
            hand: ShotHand::Main,
            e_flags: EF_ZOOMING,
            origin: shared_origin,
            last_shot: false,
            mounted: false,
        });
        let zoomed = route_cgame_vfx(&zoomed_out, &c, &mut 1);
        assert!(
            zoomed.vfx.is_empty(),
            "EF_ZOOMING shot must emit no flash or brass, got {:?}",
            zoomed.vfx
        );

        // #399: 1P mounted tank MG passes real `EF_MOUNTEDTANK` flags so `eject_brass` hits the
        // mounted belt-fed `BrassModel::MachineGun` branch in first person, leaving the gun's
        // `tag_brass` (`cg_weapons.c:226-235`).
        let tank_anchors = MuzzleAnchors {
            first_person_brass: Some(FirstPersonBrass {
                client: 1,
                func: EjectBrassFunc::MachineGun,
                weapon: WeaponId::MobileMg42.as_i32(),
                e_flags: EF_MOUNTEDTANK,
                points: [glam::Vec3::new(99.0, 99.0, 99.0); 2],
                axis: glam::Mat3::IDENTITY,
                velocity: glam::Vec3::ZERO,
                origin: shared_origin,
                third_person_offset: glam::Vec3::ZERO,
            }),
            ..MuzzleAnchors::default()
        };
        let mut tank_out = CGameOutput::new();
        tank_out.shots.push(CGameShotEvent {
            shooter_entity_num: 1,
            weapon: WeaponId::MobileMg42,
            hand: ShotHand::Mounted,
            e_flags: EF_MOUNTEDTANK,
            origin: shared_origin,
            last_shot: false,
            mounted: true,
        });
        let mut tank_ctx = c;
        tank_ctx.anchors = Some(&tank_anchors);
        let tank_routed = route_cgame_vfx(&tank_out, &tank_ctx, &mut 1);
        // `isSelfFirstPerson`: the viewmodel's `tag_brass` point, not `origin` + breech offset.
        let expected_tank_breech = et_pos_to_bevy(glam::Vec3::new(99.0, 99.0, 99.0));
        let tank_casing = tank_routed
            .vfx
            .iter()
            .find_map(|v| match v {
                SpawnVfxEvent::ShellCasing { pos, model, .. } => Some((*pos, *model)),
                _ => None,
            })
            .expect("1P mounted tank MG must eject belt-fed brass");
        assert_eq!(tank_casing.1, BrassModel::MachineGun);
        assert!((tank_casing.0 - expected_tank_breech).length() < 1e-3);
    }

    #[test]
    fn melee_scale_impacts_route_to_subtle_melee_impact_while_bullets_keep_impact_sparks() {
        let mut out = CGameOutput::default();
        out.vfx
            .push(vfx(VfxKind::ImpactSparks, 0.25, [1.0, 0.85, 0.4, 1.0]));
        out.vfx
            .push(vfx(VfxKind::ImpactSparks, 0.8, [1.0, 0.85, 0.4, 1.0]));
        out.vfx
            .push(vfx(VfxKind::ImpactSparks, 1.0, [1.0, 0.92, 0.65, 1.0]));
        let routed = route_cgame_vfx(&out, &ctx(), &mut 1);
        assert_eq!(routed.vfx.len(), 3);
        assert!(matches!(
            routed.vfx[0],
            SpawnVfxEvent::MeleeImpact {
                surface: ImpactSurface::Stone,
                ..
            }
        ));
        assert!(matches!(
            routed.vfx[1],
            SpawnVfxEvent::ImpactSparks {
                surface: ImpactSurface::Stone,
                ..
            }
        ));
        assert!(matches!(routed.vfx[2], SpawnVfxEvent::ToolSparks { .. }));
    }

    #[test]
    fn splash_intensity_follows_how_fast_the_body_meets_the_water() {
        let wade = water_entry_intensity(glam::Vec3::new(120.0, 0.0, 0.0));
        let jump = water_entry_intensity(glam::Vec3::new(250.0, 0.0, -270.0));
        let fall = water_entry_intensity(glam::Vec3::new(0.0, 0.0, -900.0));
        assert_eq!(wade, 0.25);
        assert!((0.8..1.2).contains(&jump), "{jump}");
        assert_eq!(fall, 2.0);
        // Rising out of the water does not count as hitting it, and falling straight down
        // beats running in at the same speed.
        assert_eq!(
            water_entry_intensity(glam::Vec3::new(0.0, 0.0, 600.0)),
            0.25
        );
        assert!(
            water_entry_intensity(glam::Vec3::new(0.0, 0.0, -400.0))
                > water_entry_intensity(glam::Vec3::new(400.0, 0.0, 0.0))
        );
        let walk_out = water_exit_intensity(glam::Vec3::new(60.0, 0.0, 0.0));
        let leap_out = water_exit_intensity(glam::Vec3::new(200.0, 0.0, 270.0));
        assert_eq!(walk_out, 0.2);
        assert!(leap_out > 0.8 && leap_out <= 1.2, "{leap_out}");
        // Leaving never throws up as much as a hard entry.
        assert!(water_exit_intensity(glam::Vec3::new(0.0, 0.0, 2000.0)) < fall);
        assert_eq!(water_entry_intensity(glam::Vec3::NAN), 0.25);
        assert_eq!(water_exit_intensity(glam::Vec3::NAN), 0.2);
    }

    #[test]
    fn players_crossing_a_water_surface_splash_ripple_and_drip() {
        let origin = glam::Vec3::new(10.0, 20.0, 30.0);
        let swimmer = test_entity(
            7,
            origin,
            etgold_net::EntityState {
                number: 7,
                ..Default::default()
            },
        );
        let swimmer = InterpolatedEntity {
            velocity: glam::Vec3::new(150.0, 0.0, 200.0),
            ..swimmer
        };
        let entities = [swimmer];
        let route = |kind, scale, c: &VfxRouteCtx<'_>| {
            let mut out = CGameOutput::default();
            out.vfx.push(vfx(kind, scale, [0.85, 0.92, 1.0, 0.8]));
            route_cgame_vfx(&out, c, &mut 1)
        };
        let styles = |routed: &RoutedVfx| -> Vec<SplashStyle> {
            routed.splashes.iter().map(|s| s.style).collect()
        };

        // The first-person viewer jumping in: a hard splash at their feet without the centre
        // jet, foam and three staggered ripple trains, and no drips.
        let mut own = ctx();
        own.local.origin = origin;
        own.local.velocity = glam::Vec3::new(200.0, 0.0, -500.0);
        let routed = route(VfxKind::WaterEnter, 1.0, &own);
        let [
            SpawnVfxEvent::WaterSplash {
                pos,
                vel,
                intensity,
                exit: false,
                around_viewer: true,
            },
        ] = routed.vfx.as_slice()
        else {
            panic!("{:?}", routed.vfx);
        };
        assert_eq!(*pos, et_pos_to_bevy(origin + glam::Vec3::Z * PLAYER_FEET_Z));
        assert_eq!(*vel, et_dir_to_bevy(own.local.velocity));
        assert!(*intensity > 1.2, "{intensity}");
        assert_eq!(
            styles(&routed),
            [
                SplashStyle::Foam,
                SplashStyle::Ripples,
                SplashStyle::Ripples,
                SplashStyle::Ripples
            ]
        );
        let delays: Vec<f32> = routed.splashes.iter().map(|s| s.delay_sec).collect();
        assert_eq!(delays, [0.0, 0.0, 0.28, 0.6]);
        assert!(routed.splashes.iter().all(|s| s.pos == *pos));

        // Their head going under: nothing thrown up at eye level, only the surface stirs.
        let routed = route(VfxKind::WaterEnter, 0.5, &own);
        assert!(routed.vfx.is_empty(), "{:?}", routed.vfx);
        assert_eq!(routed.splashes.len(), 3);
        assert!(
            routed
                .splashes
                .iter()
                .all(|s| s.pos == et_pos_to_bevy(origin + glam::Vec3::Z * PLAYER_EYE_Z))
        );

        // Another player climbing out: a small splash leaning their way, ripples that reach
        // less far than an entry of the same intensity, and drips that follow them.
        let mut other = ctx();
        other.entities = &entities;
        other.local.origin = glam::Vec3::new(900.0, 0.0, 0.0);
        let routed = route(VfxKind::WaterExit, 1.0, &other);
        let [
            SpawnVfxEvent::WaterSplash {
                intensity,
                exit: true,
                around_viewer: false,
                ..
            },
            SpawnVfxEvent::WaterDrips {
                pos,
                follow: Some(7),
                offset,
                duration_sec,
                rate,
                ..
            },
        ] = routed.vfx.as_slice()
        else {
            panic!("{:?}", routed.vfx);
        };
        assert_eq!(*intensity, water_exit_intensity(entities[0].velocity));
        assert_eq!(*pos, et_pos_to_bevy(origin));
        assert!(offset.y > 0.0 && *duration_sec > 1.4 && *rate > 22.0);
        assert_eq!(
            styles(&routed),
            [
                SplashStyle::Foam,
                SplashStyle::Ripples,
                SplashStyle::Ripples
            ]
        );
        assert!(routed.splashes[1].radius < 34.0 + 46.0 * *intensity);

        // Their head coming back up: drips from head height for a shorter while.
        let routed = route(VfxKind::WaterExit, 0.5, &other);
        assert!(matches!(
            routed.vfx.as_slice(),
            [
                SpawnVfxEvent::WaterSplash { exit: true, .. },
                SpawnVfxEvent::WaterDrips {
                    follow: Some(7),
                    ..
                }
            ]
        ));
        // The viewer's own body out of the water: no drips on a body they cannot see, but the
        // same body in third person does drip.
        let routed = route(VfxKind::WaterExit, 1.0, &own);
        assert!(matches!(
            routed.vfx.as_slice(),
            [SpawnVfxEvent::WaterSplash { exit: true, .. }]
        ));
        own.local.first_person = false;
        let routed = route(VfxKind::WaterExit, 1.0, &own);
        assert!(matches!(
            routed.vfx.as_slice(),
            [
                SpawnVfxEvent::WaterSplash {
                    around_viewer: false,
                    ..
                },
                SpawnVfxEvent::WaterDrips { .. }
            ]
        ));
    }
}
