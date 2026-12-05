use etgold_physics::{CONTENTS_WATER, MASK_SHOT, MASK_WATER, SURF_SKY};
use glam::Vec3;

use crate::bg_public::{
    EF_AAGUN_ACTIVE, EF_CROUCHING, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_PRONE, ET_AAGUN,
    ET_MG42_BARREL, ET_PLAYER,
};
use crate::interp::InterpolatedEntity;
use crate::weapons::{SoundSurface, WeaponId};

use super::EventContext;
use super::sounds::sound_surface_from_flags;

/// `WEAPON_TYPE_MG | WEAPON_TYPE_SET`: a set (deployed) machine gun.
const fn is_set_mg(weapon: i32) -> bool {
    matches!(
        WeaponId::from_i32(weapon),
        Some(WeaponId::MobileMg42Set | WeaponId::MobileBrowningSet)
    )
}

/// `BG_AdjustAAGunMuzzleForBarrel` (`bg_misc.c:4189`): the muzzle of the AA gun barrel that
/// fires next (`modelindex2` cycles through its four alternating barrels).
fn aa_gun_muzzle(aagun: &InterpolatedEntity, forward: Vec3, right: Vec3, up: Vec3) -> Vec3 {
    let origin = aagun.origin + forward * 64.0;
    match (aagun.state.modelindex2 + 3).rem_euclid(4) {
        0 => origin + right * 20.0 + up * 40.0,
        1 => origin + right * 20.0 + up * 20.0,
        2 => origin - right * 20.0 + up * 40.0,
        _ => origin - right * 20.0 + up * 20.0,
    }
}

/// `40` units out from a mounted MG42's pivot (`pos.trBase`, else its interpolated origin).
fn mg42_muzzle(mg42: &InterpolatedEntity, forward: Vec3) -> Vec3 {
    let base = if mg42.state.pos.tr_base != Vec3::ZERO {
        mg42.state.pos.tr_base
    } else {
        mg42.origin
    };
    base + forward * 40.0
}

/// `CG_FindAttachedMountedWeapon` (`cg_weapons.c:5880`): the `ET_MG42_BARREL` / `ET_AAGUN`
/// (`gun_type`) entity that `shooter` is manning; for the local client also its
/// `viewlocked_entNum`.
fn find_mounted_gun<'a>(
    ctx: &'a EventContext<'_>,
    shooter: i32,
    gun_type: i32,
) -> Option<&'a InterpolatedEntity> {
    ctx.entities
        .iter()
        .find(|e| e.e_type == gun_type && e.state.other_entity_num == shooter)
        .or_else(|| {
            (shooter == ctx.local_client_num && ctx.view_locked_ent_num > 0)
                .then(|| {
                    ctx.entities
                        .iter()
                        .find(|e| e.number == ctx.view_locked_ent_num)
                })
                .flatten()
        })
}

/// `IS_MOUNTED_TANK_BROWNING(entNum)` (`cg_local.h:4128`): returns `true` when `entity_num` is
/// mounted on an Allied Browning tank (`tank->currentState.density & 8 != 0`), following the
/// `tagParent` / `effect3Time` turret-to-hull hierarchy.
pub(super) fn is_mounted_tank_browning(ctx: &EventContext<'_>, entity_num: i32) -> bool {
    let mut cur = entity_num;
    for _ in 0..4 {
        let Some(&parent) = ctx.tag_parents.get(&cur) else {
            break;
        };
        if let Some(parent_ent) = ctx.entities.iter().find(|e| e.number == parent)
            && parent_ent.state.density & 8 != 0
        {
            return true;
        }
        // `CG_Mover`: tank hull links to its turret via `tank->currentState.effect3Time = turret`.
        if let Some(tank) = ctx
            .entities
            .iter()
            .find(|e| e.state.effect3_time == parent && e.number != parent)
            && tank.state.density & 8 != 0
        {
            return true;
        }
        if parent == cur {
            break;
        }
        cur = parent;
    }
    ctx.entities
        .iter()
        .find(|e| e.number == entity_num && e.e_type != ET_PLAYER)
        .is_some_and(|e| e.state.density & 8 != 0)
}

/// `CG_CalcMuzzlePoint` (`cg_weapons.c:5929`): accounts for mounted MG42 (`ET_MG42_BARREL` tip
/// `+40*forward`), AA gun (`BG_AdjustAAGunMuzzleForBarrel`), and mounted tank MG flash origins
/// before falling back to handheld player eye + weapon reach. `None` when a remote shooter is not
/// in the snapshot.
pub(super) fn muzzle_point(ctx: &EventContext<'_>, shooter: i32) -> Option<Vec3> {
    if shooter == ctx.local_client_num {
        let (forward, right, up) = etgold_physics::angle_vectors(ctx.view_angles);
        if ctx.view_e_flags & EF_MG42_ACTIVE != 0 {
            return Some(find_mounted_gun(ctx, shooter, ET_MG42_BARREL).map_or_else(
                || ctx.view_origin + forward * 40.0,
                |mg42| mg42_muzzle(mg42, forward),
            ));
        }
        if ctx.view_e_flags & EF_AAGUN_ACTIVE != 0
            && let Some(aagun) = find_mounted_gun(ctx, shooter, ET_AAGUN)
        {
            return Some(aa_gun_muzzle(aagun, forward, right, up));
        }
        if ctx.view_e_flags & EF_MOUNTEDTANK != 0 {
            return Some(ctx.view_origin + forward * 48.0 + right * 8.0);
        }
        let reach = if is_set_mg(ctx.view_weapon) {
            36.0
        } else {
            14.0
        };
        return Some(ctx.view_origin + forward * reach);
    }
    let e = ctx.entities.iter().find(|e| e.number == shooter)?;
    if e.e_type == ET_MG42_BARREL || e.e_flags & EF_MG42_ACTIVE != 0 {
        let mg42 = if e.e_type == ET_MG42_BARREL {
            Some(e)
        } else {
            find_mounted_gun(ctx, shooter, ET_MG42_BARREL)
        };
        if let Some(mg42) = mg42 {
            let (forward, _, _) = etgold_physics::angle_vectors(mg42.angles);
            return Some(mg42_muzzle(mg42, forward));
        }
    }
    if e.e_type == ET_AAGUN || e.e_flags & EF_AAGUN_ACTIVE != 0 {
        let aagun = if e.e_type == ET_AAGUN {
            Some(e)
        } else {
            find_mounted_gun(ctx, shooter, ET_AAGUN)
        };
        if let Some(aagun) = aagun {
            let (forward, right, up) = etgold_physics::angle_vectors(aagun.angles);
            return Some(aa_gun_muzzle(aagun, forward, right, up));
        }
    }
    if e.e_flags & EF_MOUNTEDTANK != 0 {
        let (forward, right, _) = etgold_physics::angle_vectors(e.angles);
        return Some(e.origin + Vec3::new(0.0, 0.0, 40.0) + forward * 48.0 + right * 8.0);
    }
    let (forward, _, _) = etgold_physics::angle_vectors(e.angles);
    let reach = if is_set_mg(e.weapon) { 36.0 } else { 14.0 };
    Some(if e.e_flags & EF_PRONE != 0 {
        e.origin + Vec3::new(0.0, 0.0, -8.0) + forward * reach
    } else if e.e_flags & EF_CROUCHING != 0 {
        e.origin + Vec3::new(0.0, 0.0, 16.0)
    } else {
        e.origin + Vec3::new(0.0, 0.0, 40.0) + forward * 14.0
    })
}

/// `CG_Bullet` impact surface: trace from the shooter's [`muzzle_point`] through `end`; a water
/// surface crossed first makes a water impact.
pub(super) fn bullet_impact_surface(
    ctx: &EventContext<'_>,
    muzzle: Option<Vec3>,
    end: Vec3,
) -> Option<SoundSurface> {
    let (Some(clipmap), Some(start)) = (ctx.clipmap, muzzle) else {
        return Some(SoundSurface::Default);
    };
    let dir = (end - start).normalize_or_zero();
    if dir == Vec3::ZERO {
        return Some(SoundSurface::Default);
    }
    let end = end + dir * 4.0;
    let solid = clipmap.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SHOT);
    let water = clipmap.box_trace(
        start,
        end,
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_WATER | MASK_SHOT,
    );
    if water.fraction < solid.fraction {
        return Some(SoundSurface::Water);
    }
    // `CG_MissileHitWall`: nothing at all on sky.
    (solid.surface_flags & SURF_SKY == 0).then(|| sound_surface_from_flags(solid.surface_flags))
}

/// For tracerless bullet events (Sten / MP34 misses, `EV_BULLET_HIT_WALL`), checks whether the
/// shot from `muzzle` to `end` crosses `CONTENTS_WATER`. Returns `(surface_pos, impact_in_water)`
/// when it meets a water surface.
pub(super) fn bullet_water_surface(
    ctx: &EventContext<'_>,
    muzzle: Option<Vec3>,
    end: Vec3,
) -> Option<(Vec3, bool)> {
    let (Some(clipmap), Some(start)) = (ctx.clipmap, muzzle) else {
        return None;
    };
    let delta = end - start;
    let dist = delta.length();
    if dist < 1.0 {
        return None;
    }
    let dir = delta / dist;
    let in_start = clipmap.point_contents(start, 0) & CONTENTS_WATER != 0;
    let end_probe = if dist > 4.0 {
        end - dir * 2.0
    } else {
        start.lerp(end, 0.5)
    };
    let in_end = clipmap.point_contents(end, 0) & CONTENTS_WATER != 0
        || clipmap.point_contents(end_probe, 0) & CONTENTS_WATER != 0;
    if in_start && in_end {
        return None;
    }
    let (from, to) = if in_start { (end, start) } else { (start, end) };
    let tr = clipmap.box_trace(from, to, Vec3::ZERO, Vec3::ZERO, 0, CONTENTS_WATER);
    (!tr.start_solid && tr.fraction < 1.0).then_some((tr.end_pos, in_end))
}
