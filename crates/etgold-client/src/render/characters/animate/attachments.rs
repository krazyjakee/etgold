use bevy::prelude::*;
use etgold_models::character::angle_subtract;
use etgold_models::{TagPose, angles_to_axis};

use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::characters::budget::{
    CharacterAnimLod, SkinCadenceTier, quantize_transform_angle,
};
use crate::render::characters::{AttachKind, CharacterRig};
use crate::render::models::tag_pose_to_bevy;
use crate::render::presets::{NativeTierSettings, RenderSettings};

/// Width (Quake units) of a distant `Low`-tier player silhouette billboard quad.
pub(super) const PLAYER_IMPOSTOR_WIDTH: f32 = 34.0;
/// Standing height (Quake units) of a distant `Low`-tier player silhouette billboard quad.
pub(super) const PLAYER_IMPOSTOR_HEIGHT: f32 = 72.0;
/// Vertical offset (Bevy Y-up Quake units) placing the quad base at ET player feet (`z = -24`).
pub(super) const PLAYER_IMPOSTOR_FEET_Y: f32 = -24.0;

/// Marker component attached to lightweight upright silhouette billboard quads representing
/// distant players beyond `freeze_distance` on `HardwareTier::Low` / `Software`.
#[derive(Component, Debug, Clone, Copy)]
pub struct PlayerImpostorQuad;

/// Resolve active per-tier Native character animation and impostor budgets from [`RenderSettings`]
/// and [`HardwareProfileState`] at runtime.
#[must_use]
pub(super) fn resolve_native_tier_settings(
    hw_profile: Option<&HardwareProfileState>,
    render_settings: Option<&RenderSettings>,
) -> NativeTierSettings {
    let tier = hw_profile.map_or(HardwareTier::High, |hp| hp.recommendation.tier);
    match render_settings {
        Some(settings) => settings.native_tier_settings(tier),
        None => NativeTierSettings::for_tier(tier),
    }
}

/// Returns `true` when a skeletal character rig's body surfaces should carry
/// [`bevy::light::NotShadowCaster`] so distant frozen silhouettes skip CSM shadow cascade passes.
#[must_use]
pub(in crate::render::characters) const fn should_disable_rig_shadows(
    anim_lod: CharacterAnimLod,
    preview: bool,
) -> bool {
    !preview && matches!(anim_lod, CharacterAnimLod::Frozen)
}

/// Returns `true` when a character should swap its heavy skeletal child hierarchy for a
/// lightweight team-colored upright billboard impostor quad.
#[must_use]
pub(super) const fn should_use_player_impostor(
    anim_lod: CharacterAnimLod,
    impostors_enabled: bool,
    preview: bool,
    smooth_animations: bool,
    ragdoll_active: bool,
) -> bool {
    matches!(anim_lod, CharacterAnimLod::Frozen)
        && impostors_enabled
        && !preview
        && !smooth_animations
        && !ragdoll_active
}

/// Distinct, readable uniform silhouette tint for a distant player impostor quad (`1` = Axis,
/// `2` = Allies, other = neutral).
#[must_use]
pub(super) fn player_impostor_color(team: i32) -> Color {
    match team {
        1 => Color::srgb(0.48, 0.33, 0.30),
        2 => Color::srgb(0.30, 0.42, 0.34),
        _ => Color::srgb(0.45, 0.45, 0.45),
    }
}

/// Local child [`Transform`] orienting a player impostor billboard horizontally toward `cam_pos`
/// at the exact networked player origin (`dead` flattens the silhouette to ground height).
#[must_use]
pub(super) fn player_impostor_transform(
    root_pos: Vec3,
    root_rot: Quat,
    cam_pos: Vec3,
    dead: bool,
) -> Transform {
    let to_cam = cam_pos - root_pos;
    let horiz = Vec2::new(to_cam.x, to_cam.z);
    let world_rot = if horiz.is_finite() && horiz.length_squared() > 1e-4 {
        Quat::from_rotation_y(horiz.x.atan2(horiz.y))
    } else {
        Quat::IDENTITY
    };
    let rotation = root_rot.inverse() * world_rot;
    let scale = if dead {
        Vec3::new(1.15, 0.28, 1.0)
    } else {
        Vec3::ONE
    };
    Transform {
        translation: Vec3::new(0.0, PLAYER_IMPOSTOR_FEET_Y, 0.0),
        rotation,
        scale,
    }
}

/// Updates head and head-accessory attachment transforms from relative head angles.
pub(super) fn update_head_attachments(
    rig: &mut CharacterRig,
    head_angles: glam::Vec3,
    torso_angles: glam::Vec3,
    cadence_tier: SkinCadenceTier,
    pose_changed: bool,
    transforms: &mut Query<&mut Transform, Without<CharacterRig>>,
) {
    let head_rel = glam::Vec3::new(
        angle_subtract(head_angles.x, torso_angles.x),
        angle_subtract(head_angles.y, torso_angles.y),
        angle_subtract(head_angles.z, torso_angles.z),
    );
    let head_rel_q = [
        quantize_transform_angle(head_rel.x, cadence_tier),
        quantize_transform_angle(head_rel.y, cadence_tier),
        quantize_transform_angle(head_rel.z, cadence_tier),
    ];
    if !pose_changed && rig.last_head_rel_q == Some(head_rel_q) {
        return;
    }
    rig.last_head_rel = head_rel;
    rig.last_head_rel_q = Some(head_rel_q);
    let head_tag = rig.last_head_tag_base.map(|tag| {
        tag.compose(&TagPose {
            origin: glam::Vec3::ZERO,
            axis: angles_to_axis(head_rel),
        })
    });
    for attachment in &rig.attachments {
        let tag = match attachment.kind {
            AttachKind::Head => head_tag,
            AttachKind::HeadAccessory => head_tag
                .zip(rig.head_mouth)
                .map(|(head, mouth)| head.compose(&mouth)),
            AttachKind::Body(_) => continue,
        };
        if let (Some(tag), Ok(mut transform)) = (tag, transforms.get_mut(attachment.entity)) {
            transform.set_if_neq(tag_pose_to_bevy(&tag));
        }
    }
}
