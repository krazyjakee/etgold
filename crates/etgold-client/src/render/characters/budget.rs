//! Skinning budget: quantized pose keys plus the main-camera rate / continuous-LOD selection
//! that decide when a character is re-skinned.

use bevy::camera::primitives::{Frustum, Sphere as BoundingSphere};
use bevy::math::Vec3A;
use bevy::prelude::*;
use etgold_models::{LerpFrame, MdmModel, project_radius};

use crate::render::gamemodels::ModelLodSettings;

/// Quantized skeletal pose key used to skip redundant pose evaluation & CPU skinning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CharacterPoseKey {
    pub(super) legs_old_model: usize,
    pub(super) legs_old: i32,
    pub(super) legs_model: usize,
    pub(super) legs_frame: i32,
    pub(super) legs_backlerp_q: u16,
    pub(super) torso_old_model: usize,
    pub(super) torso_old: i32,
    pub(super) torso_model: usize,
    pub(super) torso_frame: i32,
    pub(super) torso_backlerp_q: u16,
    pub(super) backlerp_steps: u16,
    pub(super) lod_q: u8,
    pub(super) torso_pitch_q: i16,
    pub(super) torso_yaw_q: i16,
    pub(super) torso_roll_q: i16,
}

#[inline]
pub(super) fn quantize_angle(deg: f32) -> i16 {
    (deg * 16.0)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Fine angle quantization (1/64 degree ≈ 0.0156°) for cheap transform-only updates (`pivot` and
/// head attachments) so rotations stay silky-smooth while skipping stationary frames.
#[inline]
pub(super) fn quantize_angle_fine(deg: f32) -> i32 {
    if !deg.is_finite() {
        return 0;
    }
    (deg * 64.0)
        .round()
        .clamp(i32::MIN as f32 * 0.5, i32::MAX as f32 * 0.5) as i32
}

/// `backlerp` buckets per animation frame for visible close-up characters outside the continuous
/// near-field smooth budget (16 sub-frame steps at 20 fps animations = 320 Hz pose cadence).
pub(super) const FULL_RATE_BACKLERP_STEPS: u16 = 16;
/// Fine `backlerp` buckets per animation frame for visible near-field characters (256 substeps ->
/// continuous sub-frame skinning on 60–360+ Hz displays while still skipping paused/identical
/// frames).
pub(super) const SMOOTH_BACKLERP_STEPS: u16 = 256;
/// Default maximum camera distance (Quake units) for continuous sub-frame character skinning.
pub(super) const SMOOTH_ANIM_MAX_DIST: f32 = 1536.0;
/// Default maximum number of closest visible near-field characters skinned smoothly per frame,
/// bounding CPU/GPU upload cost in 24–32 player combat.
pub(super) const MAX_SMOOTH_ANIM_CHARACTERS: usize = 16;
/// `backlerp` buckets per animation frame for visible mid-distance characters (240 Hz pose
/// cadence at 20 fps).
pub(super) const MID_RATE_BACKLERP_STEPS: u16 = 12;
/// `backlerp` buckets per animation frame for distant visible characters (160 Hz pose cadence at
/// 20 fps).
pub(super) const LOW_RATE_BACKLERP_STEPS: u16 = 8;
/// `backlerp` buckets per animation frame for characters only seen by shadow cascades (outside
/// the main camera frustum; 80 Hz shadow cadence).
pub(super) const SHADOW_ONLY_BACKLERP_STEPS: u16 = 4;
/// `backlerp` buckets per animation frame for distance-throttled characters beyond the tier's
/// `throttle_distance` (40 Hz pose cadence at 20 fps animations; plan §6.2, #54).
pub(super) const THROTTLED_ANIM_BACKLERP_STEPS: u16 = 2;
/// Projected bounding radius (fraction of the half view height) at or above which a character
/// animates at full rate (~360 Quake units at 90° FOV).
pub(super) const FULL_RATE_MIN_PROJECTED_RADIUS: f32 = 0.10;
/// Projected bounding radius at or above which a character animates at mid rate.
pub(super) const MID_RATE_MIN_PROJECTED_RADIUS: f32 = 0.04;
/// Continuous-LOD fraction quantization, so index buffers only rebuild on visible budget changes.
pub(super) const LOD_FRACTION_STEPS: f32 = 32.0;
/// Extra main-camera culling radius (Quake units) covering accessories past the `.mdx` bounds.
pub(super) const VIEW_CULL_MARGIN: f32 = 16.0;

/// How the main camera sees a character this frame: the skinning budget inputs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct RigView {
    /// Bounding sphere intersects the main camera frustum (not merely a shadow cascade).
    pub(super) in_main_view: bool,
    /// `RB_ProjectRadius` of the `.mdx` frame bounds (`0.0` = near plane / behind the view).
    pub(super) projected_radius: f32,
    /// `RB_CalcMDMLod` continuous-LOD fraction (`1.0` = full detail).
    pub(super) lod_fraction: f32,
}

impl RigView {
    /// No main camera (or no bounds): full rate, full detail.
    pub(super) const FULL: Self = Self {
        in_main_view: true,
        projected_radius: 0.0,
        lod_fraction: 1.0,
    };

    /// `RB_CalcMDMLod` from a projected radius with `r_lodscale` / `r_lodbias`.
    pub(super) fn from_projection(
        in_main_view: bool,
        projected_radius: f32,
        mesh: &MdmModel,
        lod: &ModelLodSettings,
    ) -> Self {
        Self {
            in_main_view,
            projected_radius,
            lod_fraction: mesh.lod_fraction(projected_radius, lod.lod_scale, lod.lod_bias as f32),
        }
    }

    /// `backlerp` buckets per animation frame: full rate when large on screen, coarser when
    /// small or only casting a shadow into view.
    pub(super) fn backlerp_steps(self) -> u16 {
        if !self.in_main_view {
            SHADOW_ONLY_BACKLERP_STEPS
        } else if self.projected_radius == 0.0
            || self.projected_radius >= FULL_RATE_MIN_PROJECTED_RADIUS
        {
            FULL_RATE_BACKLERP_STEPS
        } else if self.projected_radius >= MID_RATE_MIN_PROJECTED_RADIUS {
            MID_RATE_BACKLERP_STEPS
        } else {
            LOW_RATE_BACKLERP_STEPS
        }
    }

    /// Quantized continuous-LOD fraction (`0..=LOD_FRACTION_STEPS`).
    pub(super) fn lod_q(self) -> u8 {
        (self.lod_fraction.clamp(0.0, 1.0) * LOD_FRACTION_STEPS).round() as u8
    }
}

/// The main (non-portal, non-multiview) camera used for character culling and LOD.
pub(super) struct MainCameraView<'a> {
    pub(super) position: Vec3,
    pub(super) forward: Vec3,
    /// Projection `[5]` (`1 / tan(fov_y / 2)`).
    pub(super) proj_y: f32,
    pub(super) frustum: &'a Frustum,
}

impl<'a> MainCameraView<'a> {
    pub(super) fn new(
        (gt, projection, frustum): (&GlobalTransform, &Projection, &'a Frustum),
    ) -> Self {
        Self {
            position: gt.translation(),
            forward: *gt.forward(),
            proj_y: match projection {
                Projection::Perspective(p) => 1.0 / (p.fov * 0.5).tan().max(1e-4),
                _ => 1.0,
            },
            frustum,
        }
    }

    /// Returns `true` if a Bevy-space bounding sphere intersects the main camera frustum.
    pub(super) fn in_frustum(&self, center: Vec3, radius: f32) -> bool {
        let sphere = BoundingSphere {
            center: Vec3A::from(center),
            radius: radius + VIEW_CULL_MARGIN,
        };
        self.frustum.intersects_sphere(&sphere, true)
    }

    /// Rig view for a Bevy-space bounding sphere.
    pub(super) fn rig_view(
        &self,
        center: Vec3,
        radius: f32,
        mesh: &MdmModel,
        lod: &ModelLodSettings,
    ) -> RigView {
        let in_main_view = self.in_frustum(center, radius);
        let depth = self.forward.dot(center - self.position);
        let projected_radius = project_radius(radius, depth, self.proj_y);
        RigView::from_projection(in_main_view, projected_radius, mesh, lod)
    }
}

/// Selects up to `max_count` closest visible near-field rigs within `max_dist` (Quake units)
/// from `(id, distance_sq)` candidates, writing the winning IDs into `out_selected` without
/// allocating on steady frames.
pub(super) fn select_smooth_near_field<T: Copy + Ord>(
    candidates: &mut Vec<(T, f32)>,
    max_dist: f32,
    max_count: usize,
    out_selected: &mut Vec<T>,
) {
    out_selected.clear();
    if max_count == 0 || !max_dist.is_finite() || max_dist <= 0.0 {
        return;
    }
    let max_dist_sq = max_dist * max_dist;
    candidates.retain(|&(_, d2)| d2.is_finite() && d2 <= max_dist_sq);
    candidates.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    out_selected.extend(candidates.iter().take(max_count).map(|&(id, _)| id));
}

/// `backlerp` bucket (`0..steps`) within the current animation frame.
#[inline]
pub(super) fn quantize_backlerp(backlerp: f32, steps: u16) -> u16 {
    let bucket = (backlerp.clamp(0.0, 1.0) * f32::from(steps)).floor() as u16;
    bucket.min(steps.saturating_sub(1))
}

/// Pose key for the current lerp frames: identical keys skip pose evaluation, CPU skinning and
/// the GPU vertex re-upload.
#[cfg(test)]
pub(super) fn character_pose_key(
    legs: &LerpFrame,
    torso: &LerpFrame,
    torso_offset: glam::Vec3,
    view: RigView,
) -> CharacterPoseKey {
    character_pose_key_with_smooth(legs, torso, torso_offset, view, false)
}

/// Pose key for the current lerp frames, optionally enabling fine sub-frame `backlerp` resolution
/// ([`SMOOTH_BACKLERP_STEPS`]) for budgeted visible near-field characters
/// (`r_expSmoothAnimations`).
pub(super) fn character_pose_key_with_smooth(
    legs: &LerpFrame,
    torso: &LerpFrame,
    torso_offset: glam::Vec3,
    view: RigView,
    smooth: bool,
) -> CharacterPoseKey {
    let steps = if smooth && view.in_main_view {
        SMOOTH_BACKLERP_STEPS
    } else {
        view.backlerp_steps()
    };
    // Visible near/mid rigs aim in 1/16 degree steps, distant visible rigs in 1/4 degree steps,
    // and shadow-cascade-only rigs in whole degrees.
    let angle_div = if steps >= MID_RATE_BACKLERP_STEPS {
        1
    } else if steps >= LOW_RATE_BACKLERP_STEPS {
        4
    } else {
        16
    };
    let angle_q = |deg: f32| quantize_angle(deg) / angle_div;
    // When old and new frames are identical (e.g. a held pose or finished death animation),
    // `backlerp` has no effect on the evaluated skeleton; fold to 0 so static poses never reskin.
    let legs_same = legs.old_frame == legs.frame && legs.old_frame_model == legs.frame_model;
    let torso_same = torso.old_frame == torso.frame && torso.old_frame_model == torso.frame_model;
    CharacterPoseKey {
        legs_old_model: legs.old_frame_model,
        legs_old: legs.old_frame,
        legs_model: legs.frame_model,
        legs_frame: legs.frame,
        legs_backlerp_q: if legs_same {
            0
        } else {
            quantize_backlerp(legs.backlerp, steps)
        },
        torso_old_model: torso.old_frame_model,
        torso_old: torso.old_frame,
        torso_model: torso.frame_model,
        torso_frame: torso.frame,
        torso_backlerp_q: if torso_same {
            0
        } else {
            quantize_backlerp(torso.backlerp, steps)
        },
        backlerp_steps: steps,
        lod_q: view.lod_q(),
        torso_pitch_q: angle_q(torso_offset.x),
        torso_yaw_q: angle_q(torso_offset.y),
        torso_roll_q: angle_q(torso_offset.z),
    }
}

/// Distance-based character animation LOD tier decision (plan §6.2, #54).
///
/// Players are **never** culled or hidden by animation LOD: beyond `freeze_distance` they remain
/// visible as frozen silhouettes at their exact networked world position, preserving visibility
/// and hitbox fairness across every hardware tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CharacterAnimLod {
    /// Normal projected-radius skinning cadence (eligible for smooth near-field interpolation).
    Full,
    /// Distance-throttled skeletal updates ([`THROTTLED_ANIM_BACKLERP_STEPS`], whole-degree aim).
    Throttled,
    /// Frozen silhouette beyond `freeze_distance`: skips per-frame skeletal re-evaluation once
    /// posed (re-skins only on alive/dead state transitions or when moving back within range).
    Frozen,
}

/// Per-tier distance cutoffs governing character animation throttling and freezing (#54).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CharacterAnimLodBudget {
    /// Distance (Quake units) beyond which skeletal updates step down to
    /// [`CharacterAnimLod::Throttled`].
    pub(super) throttle_distance: f32,
    /// Distance (Quake units) beyond which skeletal evaluation freezes to
    /// [`CharacterAnimLod::Frozen`] (players remain rendered, never culled).
    pub(super) freeze_distance: f32,
    /// Maximum number of closest visible near-field rigs receiving smooth sub-frame skinning.
    pub(super) max_smooth_characters: usize,
    /// Whether frozen far players collapse to minimum silhouette LOD (`lod_q = 0`) matching
    /// `Low`-tier impostor presentation.
    pub(super) impostor_silhouette: bool,
}

impl Default for CharacterAnimLodBudget {
    fn default() -> Self {
        Self::from_tier(crate::hardware_profile::HardwareTier::High)
    }
}

impl CharacterAnimLodBudget {
    /// Build the character animation LOD budget calibrated for `tier` (#54).
    #[must_use]
    pub(super) const fn from_tier(tier: crate::hardware_profile::HardwareTier) -> Self {
        let native = crate::render::presets::NativeTierSettings::for_tier(tier);
        Self {
            throttle_distance: native.char_anim_throttle_distance,
            freeze_distance: native.char_anim_freeze_distance,
            max_smooth_characters: native.max_smooth_anim_characters,
            impostor_silhouette: native.player_impostors_enabled,
        }
    }

    /// Classify the animation LOD mode for a character at `distance` Quake units from the camera.
    /// Non-finite or negative distances degrade safely to [`CharacterAnimLod::Full`].
    #[must_use]
    pub(super) fn classify_distance(&self, distance: f32) -> CharacterAnimLod {
        if !distance.is_finite() || distance < 0.0 {
            return CharacterAnimLod::Full;
        }
        if distance >= self.freeze_distance {
            CharacterAnimLod::Frozen
        } else if distance >= self.throttle_distance {
            CharacterAnimLod::Throttled
        } else {
            CharacterAnimLod::Full
        }
    }
}

/// Stable frozen silhouette [`CharacterPoseKey`] for a distant character beyond `freeze_distance`.
///
/// Only changes if the character transitions between alive and dead (`dead`), keeping the player
/// visible at exact networked world position while eliminating per-frame CPU skinning (#54).
#[must_use]
pub(super) fn frozen_silhouette_pose_key(
    view: RigView,
    dead: bool,
    impostor_silhouette: bool,
) -> CharacterPoseKey {
    let stance = i32::from(dead);
    CharacterPoseKey {
        legs_old_model: 0,
        legs_old: stance,
        legs_model: 0,
        legs_frame: stance,
        legs_backlerp_q: 0,
        torso_old_model: 0,
        torso_old: stance,
        torso_model: 0,
        torso_frame: stance,
        torso_backlerp_q: 0,
        backlerp_steps: 0,
        lod_q: if impostor_silhouette { 0 } else { view.lod_q() },
        torso_pitch_q: 0,
        torso_yaw_q: 0,
        torso_roll_q: 0,
    }
}

/// Pose key honoring distance-based [`CharacterAnimLod`] throttling and freezing (#54).
#[allow(clippy::too_many_arguments)]
pub(super) fn character_pose_key_for_lod(
    legs: &LerpFrame,
    torso: &LerpFrame,
    torso_offset: glam::Vec3,
    view: RigView,
    smooth: bool,
    anim_lod: CharacterAnimLod,
    dead: bool,
    impostor_silhouette: bool,
) -> CharacterPoseKey {
    match anim_lod {
        CharacterAnimLod::Full => {
            character_pose_key_with_smooth(legs, torso, torso_offset, view, smooth)
        }
        CharacterAnimLod::Throttled => {
            let mut key = character_pose_key_with_smooth(legs, torso, torso_offset, view, false);
            let steps = key.backlerp_steps.min(THROTTLED_ANIM_BACKLERP_STEPS);
            let legs_same =
                legs.old_frame == legs.frame && legs.old_frame_model == legs.frame_model;
            let torso_same =
                torso.old_frame == torso.frame && torso.old_frame_model == torso.frame_model;
            key.backlerp_steps = steps;
            key.legs_backlerp_q = if legs_same {
                0
            } else {
                quantize_backlerp(legs.backlerp, steps)
            };
            key.torso_backlerp_q = if torso_same {
                0
            } else {
                quantize_backlerp(torso.backlerp, steps)
            };
            key.torso_pitch_q = quantize_angle(torso_offset.x) / 16;
            key.torso_yaw_q = quantize_angle(torso_offset.y) / 16;
            key.torso_roll_q = quantize_angle(torso_offset.z) / 16;
            key
        }
        CharacterAnimLod::Frozen => frozen_silhouette_pose_key(view, dead, impostor_silhouette),
    }
}

#[cfg(test)]
mod anim_lod_tests {
    use super::*;
    use crate::hardware_profile::HardwareTier;

    #[test]
    fn distance_based_anim_lod_throttles_and_freezes_per_tier() {
        let low = CharacterAnimLodBudget::from_tier(HardwareTier::Low);
        let high = CharacterAnimLodBudget::from_tier(HardwareTier::High);

        assert!(low.throttle_distance < low.freeze_distance);
        assert!(low.freeze_distance < high.freeze_distance);
        assert!(low.max_smooth_characters < high.max_smooth_characters);
        assert!(low.impostor_silhouette);
        assert!(!high.impostor_silhouette);

        assert_eq!(low.classify_distance(500.0), CharacterAnimLod::Full);
        assert_eq!(
            low.classify_distance(low.throttle_distance),
            CharacterAnimLod::Throttled
        );
        assert_eq!(
            low.classify_distance(low.freeze_distance),
            CharacterAnimLod::Frozen
        );
        assert_eq!(low.classify_distance(f32::NAN), CharacterAnimLod::Full);
        assert_eq!(low.classify_distance(-10.0), CharacterAnimLod::Full);

        // Frozen silhouette pose key stays constant as animation frames advance, eliminating
        // redundant CPU skinning while still updating on alive -> dead transition.
        let view = RigView {
            in_main_view: true,
            projected_radius: 0.01,
            lod_fraction: 0.25,
        };
        let frame_a = LerpFrame {
            frame: 10,
            old_frame: 9,
            backlerp: 0.2,
            ..LerpFrame::default()
        };
        let frame_b = LerpFrame {
            frame: 25,
            old_frame: 24,
            backlerp: 0.8,
            ..LerpFrame::default()
        };
        let frozen_a = character_pose_key_for_lod(
            &frame_a,
            &frame_a,
            glam::Vec3::new(0.0, 15.0, 0.0),
            view,
            false,
            CharacterAnimLod::Frozen,
            false,
            true,
        );
        let frozen_b = character_pose_key_for_lod(
            &frame_b,
            &frame_b,
            glam::Vec3::new(5.0, -30.0, 0.0),
            view,
            false,
            CharacterAnimLod::Frozen,
            false,
            true,
        );
        assert_eq!(frozen_a, frozen_b);
        assert_eq!(frozen_a.lod_q, 0);

        let frozen_dead = character_pose_key_for_lod(
            &frame_b,
            &frame_b,
            glam::Vec3::ZERO,
            view,
            false,
            CharacterAnimLod::Frozen,
            true,
            true,
        );
        assert_ne!(frozen_a, frozen_dead);

        // Throttled pose key caps backlerp steps to THROTTLED_ANIM_BACKLERP_STEPS.
        let throttled = character_pose_key_for_lod(
            &frame_a,
            &frame_a,
            glam::Vec3::ZERO,
            RigView::FULL,
            true,
            CharacterAnimLod::Throttled,
            false,
            false,
        );
        assert_eq!(throttled.backlerp_steps, THROTTLED_ANIM_BACKLERP_STEPS);
    }
}
