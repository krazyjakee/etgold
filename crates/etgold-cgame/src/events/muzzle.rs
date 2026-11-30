//! Weapon muzzle origin calculation (standing/crouch/prone, mounted MG42/AA/tank) and bullet
//! impact traces/VFX.

use etgold_physics::{MASK_SHOT, MASK_WATER, SURF_METAL, SURF_NOIMPACT, SURF_NOMARKS, SURF_SKY};
use glam::Vec3;

use super::sounds::sound_surface_from_flags;
use super::types::EventContext;
use crate::engine_api::{CGameDecalEvent, CGameOutput, CGameVfxEvent, DecalKind, VfxKind};
use crate::entity_const::{
    EF_AAGUN_ACTIVE, EF_CROUCHING, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_PRONE, ET_AAGUN,
    ET_MG42_BARREL, ET_PLAYER,
};
use crate::interp::InterpolatedEntity;
use crate::weapons::{SoundSurface, WeaponId};

/// `BG_PlayerMounted(eFlags)`: manning a stationary MG42, AA gun, or tank MG.
#[inline]
pub(super) const fn is_player_mounted(e_flags: i32) -> bool {
    e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK) != 0
}

/// `WEAPON_TYPE_MG | WEAPON_TYPE_SET`: a set (deployed) machine gun.
pub(super) const fn is_set_mg(weapon: i32) -> bool {
    matches!(
        WeaponId::from_i32(weapon),
        Some(WeaponId::MobileMg42Set | WeaponId::MobileBrowningSet)
    )
}

/// `BG_AdjustAAGunMuzzleForBarrel` (`bg_misc.c:4189`): offsets an AA gun origin to one of its
/// four alternating barrels.
pub(super) fn adjust_aa_gun_muzzle(
    origin: Vec3,
    forward: Vec3,
    right: Vec3,
    up: Vec3,
    barrel: i32,
) -> Vec3 {
    match barrel.rem_euclid(4) {
        0 => origin + forward * 64.0 + right * 20.0 + up * 40.0,
        1 => origin + forward * 64.0 + right * 20.0 + up * 20.0,
        2 => origin + forward * 64.0 - right * 20.0 + up * 40.0,
        _ => origin + forward * 64.0 - right * 20.0 + up * 20.0,
    }
}

/// `CG_FindAttachedMountedWeapon` (`cg_weapons.c:5880`): finds the `ET_MG42_BARREL`, `ET_AAGUN`,
/// or tag-parent tank entity that `shooter` is currently manning.
pub(super) fn find_attached_mounted_weapon<'a>(
    ctx: &'a EventContext<'_>,
    shooter: i32,
    e_flags: i32,
) -> Option<&'a InterpolatedEntity> {
    if e_flags & EF_MG42_ACTIVE != 0 {
        ctx.entities
            .iter()
            .find(|e| e.e_type == ET_MG42_BARREL && e.state.other_entity_num == shooter)
            .or_else(|| {
                (shooter == ctx.local_client_num && ctx.view_locked_ent_num > 0)
                    .then(|| {
                        ctx.entities
                            .iter()
                            .find(|e| e.number == ctx.view_locked_ent_num)
                    })
                    .flatten()
            })
    } else if e_flags & EF_AAGUN_ACTIVE != 0 {
        ctx.entities
            .iter()
            .find(|e| e.e_type == ET_AAGUN && e.state.other_entity_num == shooter)
            .or_else(|| {
                (shooter == ctx.local_client_num && ctx.view_locked_ent_num > 0)
                    .then(|| {
                        ctx.entities
                            .iter()
                            .find(|e| e.number == ctx.view_locked_ent_num)
                    })
                    .flatten()
            })
    } else if e_flags & EF_MOUNTEDTANK != 0 {
        ctx.tag_parents
            .get(&shooter)
            .and_then(|&parent| ctx.entities.iter().find(|e| e.number == parent))
    } else {
        None
    }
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
            if let Some(mg42) = find_attached_mounted_weapon(ctx, shooter, EF_MG42_ACTIVE) {
                let base = if mg42.state.pos.tr_base != Vec3::ZERO {
                    mg42.state.pos.tr_base
                } else {
                    mg42.origin
                };
                return Some(base + forward * 40.0);
            }
            return Some(ctx.view_origin + forward * 40.0);
        }
        if ctx.view_e_flags & EF_AAGUN_ACTIVE != 0
            && let Some(aagun) = find_attached_mounted_weapon(ctx, shooter, EF_AAGUN_ACTIVE)
        {
            let barrel = (aagun.state.modelindex2 + 3).rem_euclid(4);
            return Some(adjust_aa_gun_muzzle(
                aagun.origin,
                forward,
                right,
                up,
                barrel,
            ));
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
            find_attached_mounted_weapon(ctx, shooter, EF_MG42_ACTIVE)
        };
        if let Some(mg42) = mg42 {
            let (forward, _, _) = etgold_physics::angle_vectors(mg42.angles);
            let base = if mg42.state.pos.tr_base != Vec3::ZERO {
                mg42.state.pos.tr_base
            } else {
                mg42.origin
            };
            return Some(base + forward * 40.0);
        }
    }
    if e.e_type == ET_AAGUN || e.e_flags & EF_AAGUN_ACTIVE != 0 {
        let aagun = if e.e_type == ET_AAGUN {
            Some(e)
        } else {
            find_attached_mounted_weapon(ctx, shooter, EF_AAGUN_ACTIVE)
        };
        if let Some(aagun) = aagun {
            let (forward, right, up) = etgold_physics::angle_vectors(aagun.angles);
            let barrel = (aagun.state.modelindex2 + 3).rem_euclid(4);
            return Some(adjust_aa_gun_muzzle(
                aagun.origin,
                forward,
                right,
                up,
                barrel,
            ));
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

/// `CG_Bullet` impact surface: trace from the shooter's muzzle (`CG_CalcMuzzlePoint`, eye
/// height by stance) through `end`; a water surface crossed first makes a water impact.
pub(super) fn bullet_impact_surface(
    ctx: &EventContext<'_>,
    shooter: i32,
    end: Vec3,
) -> Option<SoundSurface> {
    let Some(clipmap) = ctx.clipmap else {
        return Some(SoundSurface::Default);
    };
    let Some(start) = muzzle_point(ctx, shooter) else {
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

/// The impact half of `CG_Bullet`: blood on flesh, otherwise a bullet hole (unless
/// `SURF_NOMARKS`) and sparks (unless `SURF_NOIMPACT`).
pub(super) fn emit_bullet_impact(
    out: &mut CGameOutput,
    target: Vec3,
    normal: Vec3,
    hit_flesh: bool,
    surface_flags: u32,
) {
    if hit_flesh {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::BloodImpact,
            origin: target,
            direction_or_end: normal,
            scale: 1.0,
            color: [0.7, 0.05, 0.05, 0.95],
            duration_ms: 250,
        });
        out.decals.push(CGameDecalEvent {
            kind: DecalKind::BloodSplatter,
            origin: target,
            normal,
            radius: 8.0,
        });
        return;
    }
    if (surface_flags & SURF_NOMARKS) == 0 {
        let kind = if (surface_flags & SURF_METAL) != 0 {
            DecalKind::BulletHoleMetal
        } else {
            DecalKind::BulletHole
        };
        out.decals.push(CGameDecalEvent {
            kind,
            origin: target,
            normal,
            radius: 3.0,
        });
    }
    if (surface_flags & SURF_NOIMPACT) == 0 {
        out.vfx.push(CGameVfxEvent {
            kind: VfxKind::ImpactSparks,
            origin: target,
            direction_or_end: normal,
            scale: 0.8,
            color: [1.0, 0.85, 0.4, 1.0],
            duration_ms: 200,
        });
    }
}
