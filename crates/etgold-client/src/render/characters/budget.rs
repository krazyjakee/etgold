//! Skinning budget: quantized pose keys, time-based staggered re-skin cadences, and main-camera
//! rate / continuous-LOD selection that decide when a character is re-skinned.

use bevy::camera::primitives::{Frustum, Sphere as BoundingSphere};
use bevy::math::Vec3A;
use bevy::prelude::*;
use etgold_models::{LerpFrame, MdmModel, project_radius};

use crate::render::gamemodels::ModelLodSettings;

/// Time-based skinning cadence tier governing the minimum re-skin interval, `backlerp` bucket
/// count, and torso/leg angle quantization for a character rig.
///
/// Ordered from fastest (`Smooth`) to slowest (`Throttled`) so `tier < prev_tier` detects
/// promotions (e.g. shadow-only -> visible) that should re-skin immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum SkinCadenceTier {
    /// Budgeted visible near-field characters (`r_expSmoothAnimations` / smooth pool) and
    /// off-screen limbo previews: continuous sub-frame updates whenever the pose key changes.
    Smooth,
    /// Visible close-up characters outside the smooth near-field pool (~60 Hz).
    Full,
    /// Visible mid-distance characters (~30 Hz).
    Mid,
    /// Distant visible characters (~15 Hz).
    Low,
    /// Off-screen characters only visible to shadow cascades (~10 Hz).
    ShadowOnly,
    /// Distance-throttled characters beyond `throttle_distance` (~10 Hz).
    Throttled,
}

impl SkinCadenceTier {
    /// Minimum wall/cgame-time interval (ms) between CPU re-skins for this tier.
    #[inline]
    #[must_use]
    pub(super) const fn min_interval_ms(self) -> f64 {
        match self {
            Self::Smooth => 0.0,
            Self::Full => FULL_RATE_INTERVAL_MS,
            Self::Mid => MID_RATE_INTERVAL_MS,
            Self::Low => LOW_RATE_INTERVAL_MS,
            Self::ShadowOnly => SHADOW_ONLY_INTERVAL_MS,
            Self::Throttled => THROTTLED_INTERVAL_MS,
        }
    }

    /// `backlerp` quantization steps per animation keyframe for this tier.
    #[inline]
    #[must_use]
    pub(super) const fn backlerp_steps(self) -> u16 {
        match self {
            Self::Smooth => SMOOTH_BACKLERP_STEPS,
            Self::Full => FULL_RATE_BACKLERP_STEPS,
            Self::Mid => MID_RATE_BACKLERP_STEPS,
            Self::Low => LOW_RATE_BACKLERP_STEPS,
            Self::ShadowOnly => SHADOW_ONLY_BACKLERP_STEPS,
            Self::Throttled => THROTTLED_ANIM_BACKLERP_STEPS,
        }
    }

    /// Torso aim quantization step (degrees) inside [`CharacterPoseKey`]: fine for smooth
    /// close-up rigs and progressively coarser for distant / shadow-only rigs so minor aim jitter
    /// does not force CPU re-skins.
    #[inline]
    #[must_use]
    pub(super) const fn torso_angle_step_deg(self) -> f32 {
        match self {
            Self::Smooth => 0.0625,
            Self::Full => 0.25,
            Self::Mid => 1.0,
            Self::Low => 2.0,
            Self::ShadowOnly | Self::Throttled => 4.0,
        }
    }

    /// Legs pivot and relative head rotation quantization step (degrees).
    #[inline]
    #[must_use]
    pub(super) const fn transform_angle_step_deg(self) -> f32 {
        match self {
            Self::Smooth => 1.0 / 64.0,
            Self::Full => 0.125,
            Self::Mid => 0.5,
            Self::Low => 1.0,
            Self::ShadowOnly | Self::Throttled => 2.0,
        }
    }

    /// Equivalent of [`Self::transform_angle_step_deg`] in 1/64-degree fixed units so quantized
    /// transform keys remain comparable across tier transitions.
    #[inline]
    #[must_use]
    pub(super) const fn transform_angle_step_units(self) -> i32 {
        match self {
            Self::Smooth => 1,
            Self::Full => 8,
            Self::Mid => 32,
            Self::Low => 64,
            Self::ShadowOnly | Self::Throttled => 128,
        }
    }
}

/// Per-rig record of the last completed CPU skinning pass for time-based cadence gating.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct SkinCadenceRecord {
    /// Animation clock timestamp (ms) of the last completed skin pass.
    pub(super) last_time_ms: f64,
    /// Staggered time-bucket index of the last completed skin pass.
    pub(super) last_bucket: i64,
    /// Cadence tier active during the last completed skin pass.
    pub(super) tier: SkinCadenceTier,
    /// Alive/dead state during the last completed skin pass.
    pub(super) dead: bool,
}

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
    pub(super) cadence_tier: SkinCadenceTier,
    pub(super) lod_q: u8,
    pub(super) torso_pitch_q: i16,
    pub(super) torso_yaw_q: i16,
    pub(super) torso_roll_q: i16,
}

/// Quantize `deg` to symmetric multiples of `step_deg` degrees (e.g. `0.0625` for 1/16°,
/// `2.0` for 2°).
#[inline]
pub(super) fn quantize_angle_step(deg: f32, step_deg: f32) -> i16 {
    if !deg.is_finite() || !step_deg.is_finite() || step_deg <= 0.0 {
        return 0;
    }
    (deg / step_deg)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Quantize `deg` in 1/64-degree units rounded to `tier`'s transform angle step so smooth near
/// rigs rotate silky-smoothly while distant rigs skip micro-rotations and child transform writes.
#[inline]
pub(super) fn quantize_transform_angle(deg: f32, tier: SkinCadenceTier) -> i32 {
    if !deg.is_finite() {
        return 0;
    }
    let step_deg = tier.transform_angle_step_deg();
    let step_units = tier.transform_angle_step_units();
    let steps = (deg / step_deg).round().clamp(
        (i32::MIN / step_units) as f32 * 0.5,
        (i32::MAX / step_units) as f32 * 0.5,
    ) as i32;
    steps.saturating_mul(step_units)
}

/// Number of round-robin phase slots across which throttled character rigs stagger their
/// re-skin windows.
pub(super) const SKIN_CADENCE_STAGGER_SLOTS: u32 = 16;

/// Minimum re-skin interval (ms) for [`SkinCadenceTier::Full`] (~60 Hz; 16 ms avoids 60 Hz
/// display beat-skipping while skipping half the frames on 120–144+ Hz displays).
pub(super) const FULL_RATE_INTERVAL_MS: f64 = 16.0;
/// Minimum re-skin interval (ms) for [`SkinCadenceTier::Mid`] (~30 Hz).
pub(super) const MID_RATE_INTERVAL_MS: f64 = 1000.0 / 30.0;
/// Minimum re-skin interval (ms) for [`SkinCadenceTier::Low`] (~15 Hz).
pub(super) const LOW_RATE_INTERVAL_MS: f64 = 1000.0 / 15.0;
/// Minimum re-skin interval (ms) for [`SkinCadenceTier::ShadowOnly`] (10 Hz).
pub(super) const SHADOW_ONLY_INTERVAL_MS: f64 = 100.0;
/// Minimum re-skin interval (ms) for [`SkinCadenceTier::Throttled`] (10 Hz).
pub(super) const THROTTLED_INTERVAL_MS: f64 = 100.0;

/// Fine `backlerp` buckets per animation frame for visible near-field characters (256 substeps ->
/// continuous sub-frame skinning on 60–360+ Hz displays while still skipping paused/identical
/// frames).
pub(super) const SMOOTH_BACKLERP_STEPS: u16 = 256;
/// `backlerp` buckets per animation frame for visible close-up characters outside the continuous
/// near-field smooth budget (4 steps = 12.5 ms at 20 fps, further gated to ~60 Hz by
/// [`FULL_RATE_INTERVAL_MS`]).
pub(super) const FULL_RATE_BACKLERP_STEPS: u16 = 4;
/// Default maximum camera distance (Quake units) for continuous sub-frame character skinning.
pub(super) const SMOOTH_ANIM_MAX_DIST: f32 = 1536.0;
/// Default maximum number of closest visible near-field characters skinned smoothly per frame,
/// bounding CPU/GPU upload cost in 24–32 player combat.
pub(super) const MAX_SMOOTH_ANIM_CHARACTERS: usize = 16;
/// `backlerp` buckets per animation frame for visible mid-distance characters (2 steps = 25 ms at
/// 20 fps, further gated to ~30 Hz by [`MID_RATE_INTERVAL_MS`]).
pub(super) const MID_RATE_BACKLERP_STEPS: u16 = 2;
/// `backlerp` buckets per animation frame for distant visible characters (1 step per keyframe,
/// further gated to ~15 Hz by [`LOW_RATE_INTERVAL_MS`]).
pub(super) const LOW_RATE_BACKLERP_STEPS: u16 = 1;
/// `backlerp` buckets per animation frame for characters only seen by shadow cascades (1 step per
/// keyframe, further gated to 10 Hz by [`SHADOW_ONLY_INTERVAL_MS`]).
pub(super) const SHADOW_ONLY_BACKLERP_STEPS: u16 = 1;
/// `backlerp` buckets per animation frame for distance-throttled characters beyond the tier's
/// `throttle_distance` (1 step per keyframe, further gated to 10 Hz by [`THROTTLED_INTERVAL_MS`]).
pub(super) const THROTTLED_ANIM_BACKLERP_STEPS: u16 = 1;
/// Projected bounding radius (fraction of the half view height) at or above which a character
/// animates at full rate (~360 Quake units at 90° FOV).
pub(super) const FULL_RATE_MIN_PROJECTED_RADIUS: f32 = 0.10;
/// Projected bounding radius at or above which a character animates at mid rate.
pub(super) const MID_RATE_MIN_PROJECTED_RADIUS: f32 = 0.04;
/// Continuous-LOD fraction quantization, so index buffers only rebuild on visible budget changes.
pub(super) const LOD_FRACTION_STEPS: f32 = 32.0;
/// Extra main-camera culling radius (Quake units) covering accessories past the `.mdx` bounds.
pub(super) const VIEW_CULL_MARGIN: f32 = 16.0;

/// Phase-shifted time-slot index for `now_ms` at `tier`'s cadence, staggered by `stagger_slot`
/// using a 4-bit Van der Corput reversal so any group of 2, 4, 8, or 16 rigs sharing a throttled
/// tier spreads its re-skin frames evenly across the interval.
#[must_use]
pub(super) fn staggered_cadence_bucket(
    now_ms: f64,
    tier: SkinCadenceTier,
    stagger_slot: u32,
) -> i64 {
    let interval_ms = tier.min_interval_ms();
    if !now_ms.is_finite() || interval_ms <= 0.0 {
        return 0;
    }
    let phase_slot = (stagger_slot & (SKIN_CADENCE_STAGGER_SLOTS - 1)).reverse_bits() >> 28;
    let phase_ms = (f64::from(phase_slot) / f64::from(SKIN_CADENCE_STAGGER_SLOTS)) * interval_ms;
    ((now_ms + phase_ms) / interval_ms).floor() as i64
}

/// Returns `true` when a rig is permitted to run a CPU skinning pass at `now_ms` under `tier`.
///
/// Always allows the initial skin pass (`prev.is_none()`), continuous smooth rigs
/// ([`SkinCadenceTier::Smooth`]), promotions to a faster tier (e.g. shadow-only -> visible),
/// alive/dead state flips, and backwards clock jumps (demo seek / map restart). Otherwise gates
/// re-skins to one pass per phase-staggered [`SkinCadenceTier::min_interval_ms`] window.
#[must_use]
pub(super) fn cadence_allows_reskin(
    prev: Option<SkinCadenceRecord>,
    now_ms: f64,
    tier: SkinCadenceTier,
    slot_index: u32,
    dead: bool,
) -> bool {
    let Some(prev) = prev else {
        return true;
    };
    if tier == SkinCadenceTier::Smooth || tier < prev.tier || dead != prev.dead {
        return true;
    }
    if !now_ms.is_finite() || !prev.last_time_ms.is_finite() || now_ms < prev.last_time_ms {
        return true;
    }
    let interval_ms = tier.min_interval_ms();
    if now_ms - prev.last_time_ms >= interval_ms {
        return true;
    }
    let bucket = staggered_cadence_bucket(now_ms, tier, slot_index);
    if tier != prev.tier {
        let prev_bucket_at_new_tier = staggered_cadence_bucket(prev.last_time_ms, tier, slot_index);
        bucket != prev_bucket_at_new_tier
    } else {
        bucket != prev.last_bucket
    }
}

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

    /// Time-based skinning cadence tier from visibility, projected size, smooth near-field
    /// eligibility, and distance-based [`CharacterAnimLod`].
    #[must_use]
    pub(super) fn cadence_tier(self, smooth: bool, anim_lod: CharacterAnimLod) -> SkinCadenceTier {
        if matches!(
            anim_lod,
            CharacterAnimLod::Throttled | CharacterAnimLod::Frozen
        ) {
            return SkinCadenceTier::Throttled;
        }
        if !self.in_main_view {
            SkinCadenceTier::ShadowOnly
        } else if smooth {
            SkinCadenceTier::Smooth
        } else if self.projected_radius == 0.0
            || self.projected_radius >= FULL_RATE_MIN_PROJECTED_RADIUS
        {
            SkinCadenceTier::Full
        } else if self.projected_radius >= MID_RATE_MIN_PROJECTED_RADIUS {
            SkinCadenceTier::Mid
        } else {
            SkinCadenceTier::Low
        }
    }

    /// `backlerp` buckets per animation frame: full rate when large on screen, coarser when
    /// small or only casting a shadow into view.
    #[cfg(test)]
    pub(super) fn backlerp_steps(self) -> u16 {
        self.cadence_tier(false, CharacterAnimLod::Full)
            .backlerp_steps()
    }

    /// Quantized continuous-LOD fraction (`0..=LOD_FRACTION_STEPS`).
    pub(super) fn lod_q(self) -> u8 {
        (self.lod_fraction.clamp(0.0, 1.0) * LOD_FRACTION_STEPS).round() as u8
    }
}

/// Baseline `1 / tan(fov_y / 2)` for standard 90° Hor+ FOV (`tan(fov_y / 2) = 0.75` at every
/// aspect ratio). Narrower zoomed FOVs (scopes, binoculars) produce a larger `proj_y` and
/// divide animation LOD distance by the optical magnification factor.
const BASE_HOR_PLUS_PROJ_Y: f32 = 4.0 / 3.0;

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

    /// Optical zoom magnification relative to standard 90° Hor+ FOV (`>= 1.0`).
    #[inline]
    pub(super) fn zoom_magnification(&self) -> f32 {
        if self.proj_y.is_finite() && self.proj_y > BASE_HOR_PLUS_PROJ_Y {
            self.proj_y / BASE_HOR_PLUS_PROJ_Y
        } else {
            1.0
        }
    }

    /// Zoom-compensated distance (Quake units) for animation LOD: looking through a sniper
    /// scope or binoculars shrinks effective distance by the optical magnification so distant
    /// targets animate cleanly instead of freezing or dropping to coarse cadence.
    #[inline]
    pub(super) fn effective_distance(&self, world_dist: f32) -> f32 {
        if !world_dist.is_finite() || world_dist < 0.0 {
            return world_dist;
        }
        world_dist / self.zoom_magnification()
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

/// Selects up to `max_count` closest entities within `max_dist` (Quake units) from
/// `(id, distance_sq)` candidates, writing the winning IDs into `out_selected` without
/// allocating on steady frames.
pub(crate) fn select_nearest_entities<T: Copy + Ord>(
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

/// Pose key for the current lerp frames under an explicit [`SkinCadenceTier`].
pub(super) fn character_pose_key_for_tier(
    legs: &LerpFrame,
    torso: &LerpFrame,
    torso_offset: glam::Vec3,
    view: RigView,
    tier: SkinCadenceTier,
) -> CharacterPoseKey {
    let steps = tier.backlerp_steps();
    let angle_step = tier.torso_angle_step_deg();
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
        cadence_tier: tier,
        lod_q: view.lod_q(),
        torso_pitch_q: quantize_angle_step(torso_offset.x, angle_step),
        torso_yaw_q: quantize_angle_step(torso_offset.y, angle_step),
        torso_roll_q: quantize_angle_step(torso_offset.z, angle_step),
    }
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
    let tier = view.cadence_tier(smooth, CharacterAnimLod::Full);
    character_pose_key_for_tier(legs, torso, torso_offset, view, tier)
}

/// Distance-based character animation LOD tier decision.
///
/// Players are never culled by animation LOD. Beyond `freeze_distance`, moving players still
/// animate at a reduced cadence while idle players can use a static silhouette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CharacterAnimLod {
    /// Normal projected-radius skinning cadence (eligible for smooth near-field interpolation).
    Full,
    /// Distance-throttled skeletal updates ([`THROTTLED_ANIM_BACKLERP_STEPS`], 10 Hz cadence,
    /// coarse aim quantization).
    Throttled,
    /// Frozen silhouette beyond `freeze_distance`: skips skeletal re-evaluation until the
    /// character moves, changes alive/dead state or comes back within range.
    Frozen,
}

impl CharacterAnimLod {
    /// Apply before choosing either a billboard or a skeletal pose. Both would otherwise
    /// freeze a moving player on tiers with impostors enabled.
    pub(super) fn for_locomotion(self, dead: bool, idle: bool) -> Self {
        if self == Self::Frozen && !dead && !idle {
            Self::Throttled
        } else {
            self
        }
    }
}

/// Per-tier distance cutoffs governing character animation throttling and freezing.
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
    /// Build the character animation LOD budget calibrated for `tier`.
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
/// visible at exact networked world position while eliminating per-frame CPU skinning.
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
        cadence_tier: SkinCadenceTier::Throttled,
        lod_q: if impostor_silhouette { 0 } else { view.lod_q() },
        torso_pitch_q: 0,
        torso_yaw_q: 0,
        torso_roll_q: 0,
    }
}

/// Pose key honoring distance-based [`CharacterAnimLod`] throttling and freezing.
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
            character_pose_key_for_tier(legs, torso, torso_offset, view, SkinCadenceTier::Throttled)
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

    #[test]
    fn scoped_zoom_shrinks_effective_anim_lod_distance() {
        let frustum = Frustum::default();
        let unzoomed = MainCameraView {
            position: Vec3::ZERO,
            forward: Vec3::NEG_Z,
            proj_y: BASE_HOR_PLUS_PROJ_Y,
            frustum: &frustum,
        };
        assert!((unzoomed.zoom_magnification() - 1.0).abs() < 1e-5);
        assert!((unzoomed.effective_distance(8000.0) - 8000.0).abs() < 1e-3);

        // Sniper 20° Hor+ FOV (`tan(fov_y / 2) = 0.75 * tan(10°) ≈ 0.13225`, ~5.67x zoom).
        let scoped = MainCameraView {
            position: Vec3::ZERO,
            forward: Vec3::NEG_Z,
            proj_y: 1.0 / (0.75 * 10.0_f32.to_radians().tan()),
            frustum: &frustum,
        };
        assert!(scoped.zoom_magnification() > 5.0);
        let eff = scoped.effective_distance(8000.0);
        assert!(
            eff < 1500.0,
            "expected zoomed effective distance < 1500, got {eff}"
        );
        let low = CharacterAnimLodBudget::from_tier(HardwareTier::Low);
        assert_eq!(low.classify_distance(8000.0), CharacterAnimLod::Frozen);
        assert_eq!(low.classify_distance(eff), CharacterAnimLod::Full);
    }
}
