//! Muzzle poses for routed firing effects: live re-projection of the first-person `tag_flash`,
//! shooter resolution for unpaired events and `WP_PLIERS` spark contact points.

use bevy::prelude::*;
use etgold_cgame::CGameOutput;
use etgold_physics::contents::MASK_SHOT;

use super::VfxRouteCtx;
use crate::render::coords::et_angles_to_bevy_quat;
use crate::render::weapons::MuzzleAnchors;
use crate::vfx::et_pos_to_bevy;

/// `CG_SpawnTracer`: the `tag_flash` replaces the computed muzzle when within this distance.
pub(super) const TRACER_TAG_SNAP: f32 = 64.0;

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
        et_pos_to_bevy(axis.x_axis).normalize_or(Vec3::NEG_Z),
    )
}

/// Resolves the shooter entity for a fire / overheat event at `origin`: prefers the paired
/// `EV_FIRE_WEAPON` audio event, falling back to matching `origin` against the local predicted
/// player and interpolated entities so silent tools (`WP_PLIERS`, `WP_MEDIC_SYRINGE`) are still
/// identified.
pub(super) fn resolve_flash_shooter(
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
pub(super) fn resolve_muzzle_pose_for_hand(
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
pub(super) fn resolve_muzzle_pose(ctx: &VfxRouteCtx<'_>, shooter: i32) -> Option<(Vec3, Vec3)> {
    let left_hand = ctx.anchors.is_some_and(|a| a.akimbo_fire(shooter));
    resolve_muzzle_pose_for_hand(ctx, shooter, left_hand)
}

/// Contact point and outward surface normal (Bevy space) for subtle `WP_PLIERS` repair sparks.
pub(super) fn tool_spark_pose(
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
            return (et_pos_to_bevy(tr.end_pos), et_pos_to_bevy(tr.plane_normal));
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
            et_pos_to_bevy(-dir_et).normalize_or(Vec3::Y),
        );
    }
    let tip_et = start_et + dir_et * 28.0 - glam::Vec3::Z * 4.0;
    (
        et_pos_to_bevy(tip_et),
        et_pos_to_bevy(-dir_et).normalize_or(Vec3::Y),
    )
}

/// Muzzle `tag_flash` within [`TRACER_TAG_SNAP`] of `start` (Bevy space).
pub(super) fn snap_to_muzzle(anchors: Option<&MuzzleAnchors>, start: Vec3) -> Vec3 {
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
