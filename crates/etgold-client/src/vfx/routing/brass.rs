//! Brass ejection (`CG_MachineGunEjectBrass` / `CG_PanzerFaustEjectBrass`).

use etgold_cgame::WeaponId;
use etgold_physics::contents::{CONTENTS_SLIME, CONTENTS_WATER};

use super::{VfxRouteCtx, shooter_e_flags};
use crate::render::coords::bevy_to_et_pos;
use crate::render::weapons::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING, EjectBrassFunc,
};
use crate::vfx::particles::BrassModel;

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

/// [`BrassShot`] for `entity_num`'s shot using an explicit firing hand, event-time weapon, and
/// `eFlags` (#387, #399, #411). Returns `None` when `EF_ZOOMING` is set or the weapon ejects no
/// brass.
pub(super) fn brass_shot_for_hand(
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
            c.point_contents(p, 0) & (CONTENTS_WATER | CONTENTS_SLIME)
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
pub(super) fn brass_shot(ctx: &VfxRouteCtx<'_>, entity_num: i32) -> Option<BrassShot> {
    let left_hand = ctx.anchors.is_some_and(|a| a.akimbo_fire(entity_num));
    brass_shot_for_hand(ctx, entity_num, left_hand, None, None, false)
}
